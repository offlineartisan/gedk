//! Integration tests, parity verification, zero-allocation checks, and microbenchmarks
//! for Backports B3, B4 & B5 (`soa_bus` and `simd_dsp`).

use std::alloc::{GlobalAlloc, Layout, System};
use std::cell::Cell;
use std::hint::black_box;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Instant;

use gedk_fx_audio::simd_dsp::{
    ADAM_M_MAX_F32, ADAM_V_MAX_F32, BiQuadSsLa4F64, BiquadF32Params, DiffEqAdamConfig,
    DiffEqOptimizer, Eq3Dual16Ad, Eq3Dual16Coeffs, Eq3F32Params, FEEDFORWARD_MAX_F32,
    JURY_EPS_GUARD_F32, JURY_R_SAFE_F32, SimdBackend, active_simd_backend, eq3_dual16_dense_oracle,
    gain_bcast_f64_block, gain_bcast_f64_scalar, is_jury_stable_f32, masked_fma_mix_f64_block,
    masked_fma_mix_f64_scalar, masked_gain_f64_block, masked_gain_f64_scalar, project_jury_f32,
    project_jury_f32_safe, softclip_cubic_primal_deriv, softclip_dual16_chain,
};
use gedk_fx_audio::soa_bus::{
    RotatingSoaBus, STAGE2_FRAMES, STAGE2_SOA_LEN, STAGE2_VOICES, Stage2SoaBus,
    biquad_output_within_half, clamp_half_f64, fanout_mono_to_soa16, fold_soa_to_stereo,
};

thread_local! {
    static COUNTING_THIS_THREAD: Cell<bool> = const { Cell::new(false) };
}
static RT_ALLOC_COUNT: AtomicU64 = AtomicU64::new(0);

struct CountingAlloc;

unsafe impl GlobalAlloc for CountingAlloc {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        COUNTING_THIS_THREAD.with(|flag| {
            if flag.get() {
                RT_ALLOC_COUNT.fetch_add(1, Ordering::Relaxed);
            }
        });
        unsafe { System.alloc(layout) }
    }

    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        unsafe { System.dealloc(ptr, layout) }
    }

    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
        COUNTING_THIS_THREAD.with(|flag| {
            if flag.get() {
                RT_ALLOC_COUNT.fetch_add(1, Ordering::Relaxed);
            }
        });
        unsafe { System.realloc(ptr, layout, new_size) }
    }
}

#[global_allocator]
static GLOBAL: CountingAlloc = CountingAlloc;

fn measure_allocs<F: FnOnce()>(f: F) -> u64 {
    RT_ALLOC_COUNT.store(0, Ordering::SeqCst);
    COUNTING_THIS_THREAD.with(|flag| flag.set(true));
    f();
    COUNTING_THIS_THREAD.with(|flag| flag.set(false));
    RT_ALLOC_COUNT.load(Ordering::SeqCst)
}

/// Exact Faust LCG noise generator (`no.noise`) matching Track 1 test stimuli.
struct FaustNoise {
    state: i32,
}

impl FaustNoise {
    fn new(seed: i32) -> Self {
        Self { state: seed }
    }

    fn next_f64(&mut self) -> f64 {
        self.state = self.state.wrapping_mul(1_103_515_245).wrapping_add(12_345);
        (self.state as f64) * 4.656_612_875_245_797e-10
    }

    fn next_f32(&mut self) -> f32 {
        self.state = self.state.wrapping_mul(1_103_515_245).wrapping_add(12_345);
        let s24 = self.state >> 8;
        (s24 as f32) * (1.0_f32 / 8_388_608.0_f32)
    }
}

fn df2t_reference_f64(
    b0: f64,
    b1: f64,
    b2: f64,
    a1: f64,
    a2: f64,
    input: &[f64],
    output: &mut [f64],
) {
    let mut s1 = 0.0_f64;
    let mut s2 = 0.0_f64;
    for (&x, y_out) in input.iter().zip(output.iter_mut()) {
        let y = b0.mul_add(x, s1);
        s1 = (-a1).mul_add(y, b1.mul_add(x, s2));
        s2 = (-a2).mul_add(y, b2 * x);
        *y_out = y;
    }
}

fn eq3_primal_f64(input: &[f32], p: &Eq3F32Params) -> f64 {
    let run_stage = |inp: &[f64], b: &BiquadF32Params| -> Vec<f64> {
        let b0 = b.b0 as f64;
        let b1 = b.b1 as f64;
        let b2 = b.b2 as f64;
        let a1 = b.a1 as f64;
        let a2 = b.a2 as f64;
        let mut s1 = 0.0_f64;
        let mut s2 = 0.0_f64;
        let mut out = Vec::with_capacity(inp.len());
        for &x in inp {
            let y = b0 * x + s1;
            s1 = b1 * x - a1 * y + s2;
            s2 = b2 * x - a2 * y;
            out.push(y);
        }
        out
    };
    let x0: Vec<f64> = input.iter().map(|&v| v as f64).collect();
    let y0 = run_stage(&x0, &p.s0);
    let y1 = run_stage(&y0, &p.s1);
    let y2 = run_stage(&y1, &p.s2);
    *y2.last().unwrap_or(&0.0)
}

fn eq3_primal_f64_with_delta(input: &[f32], p: &Eq3F32Params, param_idx: usize, delta: f64) -> f64 {
    let mut coeffs = [
        p.s0.b0 as f64,
        p.s0.b1 as f64,
        p.s0.b2 as f64,
        p.s0.a1 as f64,
        p.s0.a2 as f64,
        p.s1.b0 as f64,
        p.s1.b1 as f64,
        p.s1.b2 as f64,
        p.s1.a1 as f64,
        p.s1.a2 as f64,
        p.s2.b0 as f64,
        p.s2.b1 as f64,
        p.s2.b2 as f64,
        p.s2.a1 as f64,
        p.s2.a2 as f64,
    ];
    coeffs[param_idx] += delta;
    let run_stage = |inp: &[f64], c: &[f64]| -> Vec<f64> {
        let mut s1 = 0.0_f64;
        let mut s2 = 0.0_f64;
        let mut out = Vec::with_capacity(inp.len());
        for &x in inp {
            let y = c[0] * x + s1;
            s1 = c[1] * x - c[3] * y + s2;
            s2 = c[2] * x - c[4] * y;
            out.push(y);
        }
        out
    };
    let x0: Vec<f64> = input.iter().map(|&v| v as f64).collect();
    let y0 = run_stage(&x0, &coeffs[0..5]);
    let y1 = run_stage(&y0, &coeffs[5..10]);
    let y2 = run_stage(&y1, &coeffs[10..15]);
    *y2.last().unwrap_or(&0.0)
}

// ============================================================================
// 1. RotatingSoaBus, fanout_mono_to_soa16, fold_soa_to_stereo, Range Checker
// ============================================================================

#[test]
fn rotating_soa_bus_layout_rotation_and_zero_alloc() {
    assert_eq!(core::mem::align_of::<Stage2SoaBus>(), 64);
    assert_eq!(Stage2SoaBus::buffer_bytes(), 32 * 1024);
    assert_eq!(STAGE2_SOA_LEN, STAGE2_FRAMES * STAGE2_VOICES);

    let mut bus = Stage2SoaBus::new_boxed();
    let ptr_a = bus.soa_a().as_ptr() as usize;
    let ptr_b = bus.soa_b().as_ptr() as usize;
    assert_eq!(ptr_a % 64, 0, "soa_a must be 64-byte aligned");
    assert_eq!(ptr_b % 64, 0, "soa_b must be 64-byte aligned");
    assert_eq!(ptr_b - ptr_a, 16 * 1024, "soa_a and soa_b must be contiguous 16 KiB halves");

    let mut mono = [0.0_f64; STAGE2_FRAMES];
    let mut rng = FaustNoise::new(12_345);
    for (i, sample) in mono.iter_mut().enumerate() {
        *sample = if i == 3 {
            0.95 // exercises clamping to +0.5
        } else if i == 7 {
            -1.25 // exercises clamping to -0.5
        } else if i == 11 {
            f64::NAN // exercises NaN -> 0.0 sanitization
        } else {
            rng.next_f64() * 0.5
        };
    }

    let scales: [f64; 16] = core::array::from_fn(|v| 0.5 + (v as f64) * 0.03125);
    let mut out_l = [0.0_f64; STAGE2_FRAMES];
    let mut out_r = [0.0_f64; STAGE2_FRAMES];

    let allocs = measure_allocs(|| {
        // Fan out into write half (`soa_b`), rotate so `soa_b` becomes active read.
        bus.write_and_rotate(|dst| {
            fanout_mono_to_soa16(&mono, &scales, dst);
        });
        assert!(!bus.active_is_a());

        // Zero-copy split stage: read active (`soa_b`), write inactive (`soa_a`), rotate.
        bus.process_and_rotate(|src, dst| {
            gain_bcast_f64_block(src, dst, 0.75);
        });
        assert!(bus.active_is_a());

        // Fold active read half (`soa_a`) to stereo.
        fold_soa_to_stereo(bus.active_read(), STAGE2_VOICES, &mut out_l, &mut out_r);
    });
    assert_eq!(allocs, 0, "RotatingSoaBus pipeline must perform 0 heap allocations");

    // Verify exact fanout + gain + stereo fold parity
    let mut expected_soa = [0.0_f64; STAGE2_SOA_LEN];
    for t in 0..STAGE2_FRAMES {
        let clamped = clamp_half_f64(mono[t]);
        assert!(clamped.abs() <= 0.5);
        let mut l_sum = 0.0;
        let mut r_sum = 0.0;
        for v in 0..16 {
            let val = (clamped * scales[v]) * 0.75;
            expected_soa[t * 16 + v] = val;
            assert_eq!(bus.active_read()[t * 16 + v].to_bits(), val.to_bits());
            if v % 2 == 0 {
                l_sum += val;
            } else {
                r_sum += val;
            }
        }
        assert!((out_l[t] - l_sum * 0.125).abs() <= 1e-15);
        assert!((out_r[t] - r_sum * 0.125).abs() <= 1e-15);
    }

    // Verify generic RotatingSoaBus with smaller const LEN
    let mut small = RotatingSoaBus::<32>::new();
    small.soa_a_mut()[0] = 0.25;
    let (r, w) = small.read_write_split();
    w[0] = r[0] * 2.0;
    small.rotate();
    assert_eq!(small.active_read()[0], 0.5);
    small.clear();
    assert!(small.active_is_a());
    assert_eq!(small.active_read()[0], 0.0);
}

#[test]
fn biquad_range_checker_proves_safe_elision_bounds() {
    // Track 1 Stage 2 verified bounds: b0 <= 0.0625, |x| <= 0.5, |s1| <= 0.4375 -> 0.46875 <= 0.5
    assert!(biquad_output_within_half(0.0625, 0.5, 0.4375));
    assert!(biquad_output_within_half(-0.0625, 0.5, 0.4375));
    // Exact boundary: 0.5 * 0.5 + 0.25 == 0.5
    assert!(biquad_output_within_half(0.5, 0.5, 0.25));
    // Exceeds 0.5
    assert!(!biquad_output_within_half(0.5, 0.5, 0.2500001));
    // Invalid / non-finite inputs
    assert!(!biquad_output_within_half(f64::NAN, 0.5, 0.0));
    assert!(!biquad_output_within_half(0.1, f64::INFINITY, 0.0));
    assert!(!biquad_output_within_half(0.1, -0.1, 0.0));
    assert!(!biquad_output_within_half(0.1, 0.1, -0.1));
}

// ============================================================================
// 2. BiQuadSsLa4F64: 0-ULP SIMD Parity & DF2T Reference Equivalence
// ============================================================================

#[test]
fn biquad_ss_la4_zero_ulp_parity_and_df2t_equivalence() {
    // Track 1 Stage 1 resonant bandpass biquad coefficients
    let (b0, b1, b2, a1, a2) = (
        0.100_116_419_357_234_8_f64,
        0.0_f64,
        -0.100_116_419_357_234_8_f64,
        -1.456_230_589_874_905_5_f64,
        0.81_f64,
    );
    let bq = BiQuadSsLa4F64::from_biquad(b0, b1, b2, a1, a2);
    assert_eq!(core::mem::align_of::<BiQuadSsLa4F64>(), 64);

    // Test both multiple-of-4 (128) and non-multiple-of-4 (131) lengths!
    for &len in &[128usize, 131usize, 3usize, 0usize] {
        let mut rng = FaustNoise::new(42_424);
        let input: Vec<f64> = (0..len).map(|_| rng.next_f64() * 0.5).collect();

        let mut out_scalar = vec![0.0_f64; len];
        let mut st_scalar = [0.0_f64; 2];
        bq.process_block_scalar_with_state(&input, &mut out_scalar, &mut st_scalar);

        let mut out_dispatch = vec![0.0_f64; len];
        let mut st_dispatch = [0.0_f64; 2];
        bq.process_block_with_state(&input, &mut out_dispatch, &mut st_dispatch);

        for i in 0..len {
            assert_eq!(
                out_scalar[i].to_bits(),
                out_dispatch[i].to_bits(),
                "dispatch vs scalar mismatch at len={len} i={i}"
            );
        }
        assert_eq!(st_scalar[0].to_bits(), st_dispatch[0].to_bits());
        assert_eq!(st_scalar[1].to_bits(), st_dispatch[1].to_bits());

        #[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
        {
            if std::is_x86_feature_detected!("avx2") && std::is_x86_feature_detected!("fma") {
                let mut out_avx2 = vec![0.0_f64; len];
                let mut st_avx2 = [0.0_f64; 2];
                unsafe { bq.process_block_avx2_with_state(&input, &mut out_avx2, &mut st_avx2) };
                for i in 0..len {
                    assert_eq!(
                        out_scalar[i].to_bits(),
                        out_avx2[i].to_bits(),
                        "AVX2 vs scalar ULP mismatch at len={len} i={i}"
                    );
                }
                assert_eq!(st_scalar[0].to_bits(), st_avx2[0].to_bits());
                assert_eq!(st_scalar[1].to_bits(), st_avx2[1].to_bits());
            }
            if std::is_x86_feature_detected!("avx512f")
                && std::is_x86_feature_detected!("avx512vl")
                && std::is_x86_feature_detected!("fma")
            {
                let mut out_512 = vec![0.0_f64; len];
                let mut st_512 = [0.0_f64; 2];
                unsafe { bq.process_block_avx512_with_state(&input, &mut out_512, &mut st_512) };
                for i in 0..len {
                    assert_eq!(
                        out_scalar[i].to_bits(),
                        out_512[i].to_bits(),
                        "AVX-512 vs scalar ULP mismatch at len={len} i={i}"
                    );
                }
                assert_eq!(st_scalar[0].to_bits(), st_512[0].to_bits());
                assert_eq!(st_scalar[1].to_bits(), st_512[1].to_bits());
            }
        }

        // Verify tight numerical equivalence against standard DF2T biquad
        let mut out_df2t = vec![0.0_f64; len];
        df2t_reference_f64(b0, b1, b2, a1, a2, &input, &mut out_df2t);
        let max_err = out_scalar
            .iter()
            .zip(out_df2t.iter())
            .map(|(a, b)| (a - b).abs())
            .fold(0.0_f64, f64::max);
        assert!(
            max_err < 1e-13,
            "LA-4 state-space vs DF2T max error too large: {max_err:e}"
        );
    }
}

// ============================================================================
// 3. Eq3Dual16Ad: Exact Parity, Finite-Difference Gradients, Jury & 29-Write Check
// ============================================================================

#[test]
fn eq3_dual16_ad_parity_gradients_jury_and_29_writes() {
    let target_eq = Eq3F32Params {
        s0: BiquadF32Params { b0: 0.25, b1: 0.40, b2: 0.25, a1: -0.75, a2: 0.50 },
        s1: BiquadF32Params { b0: 1.05, b1: -0.60, b2: 0.40, a1: -0.58, a2: 0.45 },
        s2: BiquadF32Params { b0: 0.65, b1: -0.80, b2: 0.30, a1: 0.40, a2: 0.35 },
    };
    assert!(target_eq.is_jury_stable());
    assert_eq!(core::mem::align_of::<Eq3Dual16Coeffs>(), 64);
    assert_eq!(core::mem::align_of::<Eq3Dual16Ad>(), 64);

    // 1. Verify incremental update modifies ONLY the 29 primal slots and preserves all 15 unit tangents
    let initial_eq = Eq3F32Params {
        s0: BiquadF32Params { b0: 0.50, b1: 0.11, b2: 0.22, a1: -0.33, a2: 0.44 },
        s1: BiquadF32Params { b0: 0.90, b1: -0.21, b2: 0.31, a1: -0.41, a2: 0.51 },
        s2: BiquadF32Params { b0: 0.70, b1: -0.19, b2: 0.29, a1: 0.17, a2: 0.23 },
    };
    let before = Eq3Dual16Coeffs::from_params(&initial_eq);
    let mut updated = before;
    updated.update_primal_params(&target_eq);
    let fresh = Eq3Dual16Coeffs::from_params(&target_eq);
    assert_eq!(updated, fresh, "incremental update must exactly match full construction");

    let changed_slots = before
        .raw
        .iter()
        .zip(updated.raw.iter())
        .filter(|(a, b)| a.to_bits() != b.to_bits())
        .count();
    assert_eq!(
        changed_slots,
        Eq3Dual16Coeffs::INCREMENTAL_WRITE_COUNT,
        "update_primal_params must modify exactly 29 f32 entries"
    );

    // 2. Verify Jury projection across extreme & NaN/Inf inputs
    for &(a1, a2) in &[
        (-3.5_f32, 2.0_f32),
        (5.0_f32, -2.5_f32),
        (1.99_f32, 0.98_f32),
        (-1.99_f32, 0.98_f32),
        (0.5_f32, -0.99_f32),
        (f32::NAN, f32::NAN),
        (f32::INFINITY, f32::NEG_INFINITY),
        (-0.75_f32, 0.50_f32),
    ] {
        let (pa1, pa2) = project_jury_f32(a1, a2);
        assert!(
            is_jury_stable_f32(pa1, pa2),
            "projected ({a1}, {a2}) -> ({pa1}, {pa2}) failed Jury stability"
        );
        assert!(pa2.abs() <= 0.98_f32);
        assert!(1.0_f32 + pa2 - pa1.abs() >= 0.0099_f32);
    }

    // 3. Verify 0-ULP parity across Dense 16-lane oracle, Scalar, AVX2, AVX-512, and runtime dispatch
    let mut rng = FaustNoise::new(77_777);
    let input: Vec<f32> = (0..128).map(|_| rng.next_f32() * 0.5).collect();

    let dense_out = eq3_dual16_dense_oracle(&input, &target_eq);

    let mut ad_scalar = Eq3Dual16Ad::new(&target_eq);
    let mut out_scalar = [0.0_f32; 16];
    ad_scalar.process_block_scalar(&input, &mut out_scalar);

    let mut ad_dispatch = Eq3Dual16Ad::new(&target_eq);
    let mut out_dispatch = [0.0_f32; 16];
    ad_dispatch.process_block(&input, &mut out_dispatch);

    for lane in 0..16 {
        assert_eq!(
            dense_out[lane].to_bits(),
            out_scalar[lane].to_bits(),
            "dense vs scalar mismatch on lane {lane}"
        );
        assert_eq!(
            out_scalar[lane].to_bits(),
            out_dispatch[lane].to_bits(),
            "scalar vs dispatch mismatch on lane {lane}"
        );
    }

    #[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
    {
        if std::is_x86_feature_detected!("avx2") && std::is_x86_feature_detected!("fma") {
            let mut ad_avx2 = Eq3Dual16Ad::new(&target_eq);
            let mut out_avx2 = [0.0_f32; 16];
            unsafe { ad_avx2.process_block_avx2(&input, &mut out_avx2) };
            for lane in 0..16 {
                assert_eq!(
                    out_scalar[lane].to_bits(),
                    out_avx2[lane].to_bits(),
                    "AVX2 vs scalar mismatch on lane {lane}"
                );
            }
            for i in 0..96 {
                assert_eq!(
                    ad_scalar.state[i].to_bits(),
                    ad_avx2.state[i].to_bits(),
                    "AVX2 vs scalar state mismatch at {i}"
                );
            }
        }
        if std::is_x86_feature_detected!("avx512f")
            && std::is_x86_feature_detected!("avx512vl")
            && std::is_x86_feature_detected!("fma")
        {
            let mut ad_512 = Eq3Dual16Ad::new(&target_eq);
            let mut out_512 = [0.0_f32; 16];
            unsafe { ad_512.process_block_avx512(&input, &mut out_512) };
            for lane in 0..16 {
                assert_eq!(
                    out_scalar[lane].to_bits(),
                    out_512[lane].to_bits(),
                    "AVX-512 vs scalar mismatch on lane {lane}"
                );
            }
            for i in 0..96 {
                assert_eq!(
                    ad_scalar.state[i].to_bits(),
                    ad_512.state[i].to_bits(),
                    "AVX-512 vs scalar state mismatch at {i}"
                );
            }
        }
    }

    // 4. Verify all 15 derivatives against central finite differences in f64!
    let primal_ref = eq3_primal_f64(&input, &target_eq);
    assert!(
        ((out_dispatch[0] as f64) - primal_ref).abs() < 1e-5,
        "primal output mismatch: ad={} ref={}",
        out_dispatch[0],
        primal_ref
    );

    let eps = 1e-6_f64;
    for p_idx in 0..15 {
        let y_plus = eq3_primal_f64_with_delta(&input, &target_eq, p_idx, eps);
        let y_minus = eq3_primal_f64_with_delta(&input, &target_eq, p_idx, -eps);
        let fd_grad = (y_plus - y_minus) / (2.0 * eps);
        let ad_grad = out_dispatch[1 + p_idx] as f64;
        let abs_err = (ad_grad - fd_grad).abs();
        let rel_err = abs_err / fd_grad.abs().max(1.0);
        assert!(
            rel_err < 1e-4,
            "AD vs central-FD gradient mismatch for param {p_idx}: ad={ad_grad} fd={fd_grad} rel={rel_err:e}"
        );
    }
}

// ============================================================================
// 4. Predicated / Masked Float Gain & Gated Routing Kernels (Track 2)
// ============================================================================

#[test]
fn predicated_masked_gain_fma_mix_and_bcast_zero_ulp_parity() {
    // Exact Stone 2 `avx512_oracle.c` input pattern (n=1024, gain=0.5, threshold=0.0)
    let oracle_in: Vec<f64> = (0..1024)
        .map(|i| ((i & 1023) as f64) * (1.0 / 1024.0) - 0.5)
        .collect();
    let mut oracle_out = vec![0.0_f64; 1024];
    masked_gain_f64_block(&oracle_in, &mut oracle_out, 0.0, 0.5);
    // Element 0 is -0.5 < 0.0 -> -0.25; element 512 is 0.0 -> 0.0; element 1023 is 511/1024 -> unchanged
    assert_eq!(oracle_out[0].to_bits(), (-0.25_f64).to_bits());
    assert_eq!(oracle_out[512].to_bits(), (0.0_f64).to_bits());
    let expected_last: f64 = (1023.0 / 1024.0) - 0.5;
    assert_eq!(oracle_out[1023].to_bits(), expected_last.to_bits());
    // Compute deterministic Stone 2 checksum across all 1024 samples
    let mut oracle_scalar = vec![0.0_f64; 1024];
    masked_gain_f64_scalar(&oracle_in, &mut oracle_scalar, 0.0, 0.5);
    let chk_dispatch = oracle_out
        .iter()
        .fold(0u64, |acc, v| acc.rotate_left(7) ^ v.to_bits());
    let chk_scalar = oracle_scalar
        .iter()
        .fold(0u64, |acc, v| acc.rotate_left(7) ^ v.to_bits());
    assert_eq!(chk_dispatch, chk_scalar);

    // Exhaustive lengths including non-SIMD tails, negative zeros, and NaNs
    for &len in &[0usize, 1, 3, 4, 7, 8, 15, 19, 131, 1024] {
        let mut inp: Vec<f64> = (0..len)
            .map(|i| ((i as f64) * 0.137).sin() * 0.9)
            .collect();
        if len >= 6 {
            inp[1] = -0.0;
            inp[2] = 0.0;
            inp[3] = f64::NAN;
            inp[4] = -0.25;
            inp[5] = 0.25;
        }

        // --- masked_gain_f64_block ---
        let mut g_scalar = vec![0.0_f64; len];
        let mut g_dispatch = vec![0.0_f64; len];
        masked_gain_f64_scalar(&inp, &mut g_scalar, 0.0, 0.5);
        masked_gain_f64_block(&inp, &mut g_dispatch, 0.0, 0.5);
        for i in 0..len {
            assert_eq!(g_scalar[i].to_bits(), g_dispatch[i].to_bits());
        }

        // --- masked_fma_mix_f64_block ---
        let base_acc: Vec<f64> = (0..len).map(|i| ((i as f64) * 0.073).cos() * 0.4).collect();
        let mut m_scalar = base_acc.clone();
        let mut m_dispatch = base_acc.clone();
        masked_fma_mix_f64_scalar(&inp, &mut m_scalar, 0.2, 0.35);
        masked_fma_mix_f64_block(&inp, &mut m_dispatch, 0.2, 0.35);
        for i in 0..len {
            assert_eq!(m_scalar[i].to_bits(), m_dispatch[i].to_bits());
        }

        // --- gain_bcast_f64_block ---
        let mut b_scalar = vec![0.0_f64; len];
        let mut b_dispatch = vec![0.0_f64; len];
        gain_bcast_f64_scalar(&inp, &mut b_scalar, 0.625);
        gain_bcast_f64_block(&inp, &mut b_dispatch, 0.625);
        for i in 0..len {
            assert_eq!(b_scalar[i].to_bits(), b_dispatch[i].to_bits());
        }

        #[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
        {
            use gedk_fx_audio::simd_dsp::{
                gain_bcast_f64_avx2, gain_bcast_f64_avx512, masked_fma_mix_f64_avx2,
                masked_fma_mix_f64_avx512, masked_gain_f64_avx2, masked_gain_f64_avx512,
            };
            if std::is_x86_feature_detected!("avx2") && std::is_x86_feature_detected!("fma") {
                let mut g_avx2 = vec![0.0_f64; len];
                let mut m_avx2 = base_acc.clone();
                let mut b_avx2 = vec![0.0_f64; len];
                unsafe {
                    masked_gain_f64_avx2(&inp, &mut g_avx2, 0.0, 0.5);
                    masked_fma_mix_f64_avx2(&inp, &mut m_avx2, 0.2, 0.35);
                    gain_bcast_f64_avx2(&inp, &mut b_avx2, 0.625);
                }
                for i in 0..len {
                    assert_eq!(g_scalar[i].to_bits(), g_avx2[i].to_bits());
                    assert_eq!(m_scalar[i].to_bits(), m_avx2[i].to_bits());
                    assert_eq!(b_scalar[i].to_bits(), b_avx2[i].to_bits());
                }
            }
            if std::is_x86_feature_detected!("avx512f") && std::is_x86_feature_detected!("fma") {
                let mut g_512 = vec![0.0_f64; len];
                let mut m_512 = base_acc.clone();
                let mut b_512 = vec![0.0_f64; len];
                unsafe {
                    masked_gain_f64_avx512(&inp, &mut g_512, 0.0, 0.5);
                    masked_fma_mix_f64_avx512(&inp, &mut m_512, 0.2, 0.35);
                    gain_bcast_f64_avx512(&inp, &mut b_512, 0.625);
                }
                for i in 0..len {
                    assert_eq!(g_scalar[i].to_bits(), g_512[i].to_bits());
                    assert_eq!(m_scalar[i].to_bits(), m_512[i].to_bits());
                    assert_eq!(b_scalar[i].to_bits(), b_512[i].to_bits());
                }
            }
        }
    }
}

// ============================================================================
// 5. Release-Mode Microbenchmark Printout (no fragile timing assertions)
// ============================================================================

#[test]
fn simd_dsp_microbenchmark_report() {
    let backend = active_simd_backend();
    println!(
        "\n=== gedk-fx-audio Backports B3, B4 & B5 Microbenchmark (active_backend={backend:?}) ==="
    );
    assert!(matches!(
        backend,
        SimdBackend::Avx512 | SimdBackend::Avx2 | SimdBackend::Scalar
    ));

    // --- A. BiQuadSsLa4F64 (1024 samples × 20_000 iters) ---
    let bq = BiQuadSsLa4F64::from_biquad(
        0.100_116_419_357_234_8,
        0.0,
        -0.100_116_419_357_234_8,
        -1.456_230_589_874_905_5,
        0.81,
    );
    let mut rng = FaustNoise::new(12_345);
    let bq_in: Vec<f64> = (0..1024).map(|_| rng.next_f64() * 0.5).collect();
    let mut bq_out = vec![0.0_f64; 1024];
    let bq_iters = 20_000usize;
    let bq_samples = (1024 * bq_iters) as f64;
    let bq_bytes = bq_samples * 16.0;

    let mut st = [0.0_f64; 2];
    let t0 = Instant::now();
    for _ in 0..bq_iters {
        bq.process_block_scalar_with_state(black_box(&bq_in), black_box(&mut bq_out), &mut st);
    }
    let dt_bq_scalar = t0.elapsed().as_nanos() as f64;
    black_box(bq_out[1023]);
    println!(
        "  BiQuadSsLa4F64 [scalar]:  {:.4} ns/sample  ({:.2} GB/s)",
        dt_bq_scalar / bq_samples,
        bq_bytes / dt_bq_scalar
    );

    #[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
    {
        if std::is_x86_feature_detected!("avx2") && std::is_x86_feature_detected!("fma") {
            let mut st = [0.0_f64; 2];
            let t0 = Instant::now();
            for _ in 0..bq_iters {
                unsafe {
                    bq.process_block_avx2_with_state(
                        black_box(&bq_in),
                        black_box(&mut bq_out),
                        &mut st,
                    );
                }
            }
            let dt = t0.elapsed().as_nanos() as f64;
            black_box(bq_out[1023]);
            println!(
                "  BiQuadSsLa4F64 [avx2]:    {:.4} ns/sample  ({:.2} GB/s)",
                dt / bq_samples,
                bq_bytes / dt
            );
        }
        if std::is_x86_feature_detected!("avx512f")
            && std::is_x86_feature_detected!("avx512vl")
            && std::is_x86_feature_detected!("fma")
        {
            let mut st = [0.0_f64; 2];
            let t0 = Instant::now();
            for _ in 0..bq_iters {
                unsafe {
                    bq.process_block_avx512_with_state(
                        black_box(&bq_in),
                        black_box(&mut bq_out),
                        &mut st,
                    );
                }
            }
            let dt = t0.elapsed().as_nanos() as f64;
            black_box(bq_out[1023]);
            println!(
                "  BiQuadSsLa4F64 [avx512]:  {:.4} ns/sample  ({:.2} GB/s)",
                dt / bq_samples,
                bq_bytes / dt
            );
        }
    }

    // --- B. Eq3Dual16Ad (128 samples × 50_000 iters) ---
    let eq_params = Eq3F32Params {
        s0: BiquadF32Params { b0: 0.25, b1: 0.40, b2: 0.25, a1: -0.75, a2: 0.50 },
        s1: BiquadF32Params { b0: 1.05, b1: -0.60, b2: 0.40, a1: -0.58, a2: 0.45 },
        s2: BiquadF32Params { b0: 0.65, b1: -0.80, b2: 0.30, a1: 0.40, a2: 0.35 },
    };
    let eq_in: Vec<f32> = (0..128).map(|_| rng.next_f32() * 0.5).collect();
    let eq_iters = 50_000usize;
    let eq_samples = (128 * eq_iters) as f64;

    let mut ad = Eq3Dual16Ad::new(&eq_params);
    let mut last = [0.0_f32; 16];
    let t0 = Instant::now();
    for _ in 0..eq_iters {
        ad.process_block_scalar(black_box(&eq_in), black_box(&mut last));
    }
    let dt_eq_scalar = t0.elapsed().as_nanos() as f64;
    black_box(last);
    println!(
        "  Eq3Dual16Ad    [scalar]:  {:.4} ns/sample",
        dt_eq_scalar / eq_samples
    );

    #[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
    {
        if std::is_x86_feature_detected!("avx2") && std::is_x86_feature_detected!("fma") {
            let mut ad = Eq3Dual16Ad::new(&eq_params);
            let t0 = Instant::now();
            for _ in 0..eq_iters {
                unsafe { ad.process_block_avx2(black_box(&eq_in), black_box(&mut last)) };
            }
            let dt = t0.elapsed().as_nanos() as f64;
            black_box(last);
            println!("  Eq3Dual16Ad    [avx2]:    {:.4} ns/sample", dt / eq_samples);
        }
        if std::is_x86_feature_detected!("avx512f")
            && std::is_x86_feature_detected!("avx512vl")
            && std::is_x86_feature_detected!("fma")
        {
            let mut ad = Eq3Dual16Ad::new(&eq_params);
            let t0 = Instant::now();
            for _ in 0..eq_iters {
                unsafe { ad.process_block_avx512(black_box(&eq_in), black_box(&mut last)) };
            }
            let dt = t0.elapsed().as_nanos() as f64;
            black_box(last);
            println!("  Eq3Dual16Ad    [avx512]:  {:.4} ns/sample", dt / eq_samples);
        }
    }

    // --- C. masked_gain_f64_block (1024 samples × 200_000 iters) ---
    let mg_in: Vec<f64> = (0..1024)
        .map(|i| ((i & 1023) as f64) * (1.0 / 1024.0) - 0.5)
        .collect();
    let mut mg_out = vec![0.0_f64; 1024];
    let mg_iters = 200_000usize;
    let mg_samples = (1024 * mg_iters) as f64;
    let mg_bytes = mg_samples * 16.0;

    let t0 = Instant::now();
    for _ in 0..mg_iters {
        masked_gain_f64_scalar(black_box(&mg_in), black_box(&mut mg_out), 0.0, 0.5);
    }
    let dt_mg_scalar = t0.elapsed().as_nanos() as f64;
    black_box(mg_out[1023]);
    println!(
        "  masked_gain    [scalar]:  {:.4} ns/sample  ({:.2} GB/s)",
        dt_mg_scalar / mg_samples,
        mg_bytes / dt_mg_scalar
    );

    #[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
    {
        use gedk_fx_audio::simd_dsp::{masked_gain_f64_avx2, masked_gain_f64_avx512};
        if std::is_x86_feature_detected!("avx2") {
            let t0 = Instant::now();
            for _ in 0..mg_iters {
                unsafe {
                    masked_gain_f64_avx2(black_box(&mg_in), black_box(&mut mg_out), 0.0, 0.5);
                }
            }
            let dt = t0.elapsed().as_nanos() as f64;
            black_box(mg_out[1023]);
            println!(
                "  masked_gain    [avx2]:    {:.4} ns/sample  ({:.2} GB/s)",
                dt / mg_samples,
                mg_bytes / dt
            );
        }
        if std::is_x86_feature_detected!("avx512f") {
            let t0 = Instant::now();
            for _ in 0..mg_iters {
                unsafe {
                    masked_gain_f64_avx512(black_box(&mg_in), black_box(&mut mg_out), 0.0, 0.5);
                }
            }
            let dt = t0.elapsed().as_nanos() as f64;
            black_box(mg_out[1023]);
            println!(
                "  masked_gain    [avx512]:  {:.4} ns/sample  ({:.2} GB/s)",
                dt / mg_samples,
                mg_bytes / dt
            );
        }
    }

    // --- D. RotatingSoaBus (Stage2SoaBus: fanout -> gain -> rotate -> fold, 100_000 blocks) ---
    let mut bus = Stage2SoaBus::new_boxed();
    let mono_in: [f64; STAGE2_FRAMES] = core::array::from_fn(|i| ((i as f64) * 0.1).sin() * 0.45);
    let scales: [f64; 16] = core::array::from_fn(|v| 0.5 + (v as f64) * 0.03125);
    let mut out_l = [0.0_f64; STAGE2_FRAMES];
    let mut out_r = [0.0_f64; STAGE2_FRAMES];
    let bus_iters = 100_000usize;
    let bus_voice_samples = (STAGE2_SOA_LEN * bus_iters) as f64;
    let bus_bytes = bus_voice_samples * 16.0;

    let t0 = Instant::now();
    for _ in 0..bus_iters {
        bus.write_and_rotate(|dst| {
            fanout_mono_to_soa16(black_box(&mono_in), black_box(&scales), dst);
        });
        bus.process_and_rotate(|src, dst| {
            gain_bcast_f64_block(src, dst, 0.75);
        });
        fold_soa_to_stereo(
            bus.active_read(),
            STAGE2_VOICES,
            black_box(&mut out_l),
            black_box(&mut out_r),
        );
    }
    let dt_bus = t0.elapsed().as_nanos() as f64;
    black_box((out_l[127], out_r[127]));
    println!(
        "  RotatingSoaBus [32KiB]:   {:.4} ns/voice-sample  ({:.2} GB/s, {:.3} us/128fr-block)",
        dt_bus / bus_voice_samples,
        bus_bytes / dt_bus,
        (dt_bus / (bus_iters as f64)) / 1000.0
    );

    // --- E. DiffEqOptimizer::step_block (Backport B5, 128 frames @ 48 kHz × 20_000 blocks) ---
    let b5_target = make_b5_target_eq();
    let b5_init = make_b5_flat_init_eq();
    let b5_drive = 1.25_f32;
    let mut b5_rng = FaustNoise::new(2026);
    let mut b5_phase = 0.0_f32;
    let mut b5_inp = [0.0_f32; 128];
    let mut b5_tgt = [0.0_f32; 128];
    let mut b5_out = [0.0_f32; 128];
    fill_b5_excitation_block(&mut b5_rng, &mut b5_phase, &mut b5_inp);
    let mut b5_tgt_st = Eq3PrimalState::default();
    eq3_softclip_primal_block_f32(&b5_inp, &b5_target, b5_drive, &mut b5_tgt_st, &mut b5_tgt);

    let b5_blocks = 20_000usize;
    let b5_frames = (128 * b5_blocks) as f64;
    let rt_budget_us = 2_666.666_666_7_f64; // 128 frames @ 48 kHz

    // Fused kernel comparison across scalar / avx2 / avx512
    let mut b5_grad = [0.0_f32; 15];
    {
        let mut ad_sc = Eq3Dual16Ad::new(&b5_init);
        let t0 = Instant::now();
        let mut acc = 0.0_f32;
        for _ in 0..b5_blocks {
            acc += ad_sc.process_block_softclip_grad_scalar(
                black_box(&b5_inp),
                black_box(&b5_tgt),
                b5_drive,
                black_box(&mut b5_out),
                black_box(&mut b5_grad),
            );
        }
        let dt = t0.elapsed().as_nanos() as f64;
        black_box((acc, b5_grad, b5_out[127]));
        let us_blk = (dt / (b5_blocks as f64)) / 1000.0;
        println!(
            "  Eq3SoftclipGrad[scalar]:  {:.3} us/block  ({:.3} ns/frame, {:.1}x RT headroom @ 48kHz)",
            us_blk,
            dt / b5_frames,
            rt_budget_us / us_blk
        );
    }

    #[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
    {
        if std::is_x86_feature_detected!("avx2") && std::is_x86_feature_detected!("fma") {
            let mut ad_a2 = Eq3Dual16Ad::new(&b5_init);
            let t0 = Instant::now();
            let mut acc = 0.0_f32;
            for _ in 0..b5_blocks {
                acc += unsafe {
                    ad_a2.process_block_softclip_grad_avx2(
                        black_box(&b5_inp),
                        black_box(&b5_tgt),
                        b5_drive,
                        black_box(&mut b5_out),
                        black_box(&mut b5_grad),
                    )
                };
            }
            let dt = t0.elapsed().as_nanos() as f64;
            black_box((acc, b5_grad, b5_out[127]));
            let us_blk = (dt / (b5_blocks as f64)) / 1000.0;
            println!(
                "  Eq3SoftclipGrad[avx2]:    {:.3} us/block  ({:.3} ns/frame, {:.1}x RT headroom @ 48kHz)",
                us_blk,
                dt / b5_frames,
                rt_budget_us / us_blk
            );
        }
        if std::is_x86_feature_detected!("avx512f")
            && std::is_x86_feature_detected!("avx512vl")
            && std::is_x86_feature_detected!("fma")
        {
            let mut ad_512 = Eq3Dual16Ad::new(&b5_init);
            let t0 = Instant::now();
            let mut acc = 0.0_f32;
            for _ in 0..b5_blocks {
                acc += unsafe {
                    ad_512.process_block_softclip_grad_avx512(
                        black_box(&b5_inp),
                        black_box(&b5_tgt),
                        b5_drive,
                        black_box(&mut b5_out),
                        black_box(&mut b5_grad),
                    )
                };
            }
            let dt = t0.elapsed().as_nanos() as f64;
            black_box((acc, b5_grad, b5_out[127]));
            let us_blk = (dt / (b5_blocks as f64)) / 1000.0;
            println!(
                "  Eq3SoftclipGrad[avx512]:  {:.3} us/block  ({:.3} ns/frame, {:.1}x RT headroom @ 48kHz)",
                us_blk,
                dt / b5_frames,
                rt_budget_us / us_blk
            );
        }
    }

    // End-to-end DiffEqOptimizer::step_block (forward AD + softclip + MSE/grad + Adam + Jury + 29-write pack)
    let mut opt = DiffEqOptimizer::new(b5_init, DiffEqAdamConfig::default_adam(0.005, b5_drive));
    for _ in 0..512 {
        black_box(opt.step_block(&b5_inp, &b5_tgt, &mut b5_out));
    }
    let t0 = Instant::now();
    let mut checksum = 0u64;
    for _ in 0..b5_blocks {
        let mse = opt.step_block(black_box(&b5_inp), black_box(&b5_tgt), black_box(&mut b5_out));
        checksum = checksum.rotate_left(7) ^ (b5_out[127].to_bits() as u64) ^ (mse.to_bits() as u64);
    }
    let dt_opt = t0.elapsed().as_nanos() as f64;
    black_box(checksum);
    let us_per_block = (dt_opt / (b5_blocks as f64)) / 1000.0;
    let ns_per_frame = dt_opt / b5_frames;
    let rt_headroom_x = rt_budget_us / us_per_block;
    println!(
        "  DiffEqOptimizer[dispatch]: {:.3} us/block  ({:.3} ns/frame, {:.1}x RT headroom @ 48kHz, {:.3}% core)",
        us_per_block,
        ns_per_frame,
        rt_headroom_x,
        100.0 / rt_headroom_x
    );
}

#[test]
fn clamp_sae_f64_zero_ulp_parity() {
    use gedk_fx_audio::simd_dsp::{clamp_sae_f64_block, clamp_sae_f64_scalar};
    for &len in &[0usize, 3, 8, 17, 1024] {
        let input: Vec<f64> = (0..len)
            .map(|i| ((i as f64) * 0.013_711).sin() * 2.5)
            .collect();
        let (gain, lo, hi) = (1.5_f64, -0.5_f64, 0.5_f64);
        let mut out_sc = vec![0.0_f64; len];
        let mut out_dp = vec![0.0_f64; len];
        clamp_sae_f64_scalar(&input, &mut out_sc, gain, lo, hi);
        clamp_sae_f64_block(&input, &mut out_dp, gain, lo, hi);
        for i in 0..len {
            assert_eq!(out_sc[i].to_bits(), out_dp[i].to_bits(), "dispatch mismatch at len={len} i={i}");
            assert!(out_dp[i] >= lo && out_dp[i] <= hi);
        }
        #[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
        {
            use gedk_fx_audio::simd_dsp::{clamp_sae_f64_avx2, clamp_sae_f64_avx512};
            if std::is_x86_feature_detected!("avx2") {
                let mut out_2 = vec![0.0_f64; len];
                unsafe { clamp_sae_f64_avx2(&input, &mut out_2, gain, lo, hi) };
                for i in 0..len {
                    assert_eq!(out_sc[i].to_bits(), out_2[i].to_bits(), "avx2 mismatch at len={len} i={i}");
                }
            }
            if std::is_x86_feature_detected!("avx512f") {
                let mut out_512 = vec![0.0_f64; len];
                unsafe { clamp_sae_f64_avx512(&input, &mut out_512, gain, lo, hi) };
                for i in 0..len {
                    assert_eq!(out_sc[i].to_bits(), out_512[i].to_bits(), "avx512 mismatch at len={len} i={i}");
                }
            }
        }
    }
}

// ============================================================================
// 6. Backport B5: Differentiable Cubic Soft-Clipper, Fused Gradient & DiffEqOptimizer
// ============================================================================

#[derive(Default, Clone, Copy)]
struct Eq3PrimalState {
    z1_0: f32,
    z2_0: f32,
    z1_1: f32,
    z2_1: f32,
    z1_2: f32,
    z2_2: f32,
}

fn eq3_step_primal_f32(x: f32, p: &Eq3F32Params, st: &mut Eq3PrimalState) -> f32 {
    let y0 = p.s0.b0.mul_add(x, st.z1_0);
    st.z1_0 = (-p.s0.a1).mul_add(y0, p.s0.b1.mul_add(x, st.z2_0));
    st.z2_0 = (-p.s0.a2).mul_add(y0, p.s0.b2 * x);

    let y1 = p.s1.b0.mul_add(y0, st.z1_1);
    st.z1_1 = (-p.s1.a1).mul_add(y1, p.s1.b1.mul_add(y0, st.z2_1));
    st.z2_1 = (-p.s1.a2).mul_add(y1, p.s1.b2 * y0);

    let y2 = p.s2.b0.mul_add(y1, st.z1_2);
    st.z1_2 = (-p.s2.a1).mul_add(y2, p.s2.b1.mul_add(y1, st.z2_2));
    st.z2_2 = (-p.s2.a2).mul_add(y2, p.s2.b2 * y1);
    y2
}

fn eq3_softclip_primal_block_f32(
    input: &[f32],
    p: &Eq3F32Params,
    drive: f32,
    st: &mut Eq3PrimalState,
    out: &mut [f32],
) {
    for (&x, dst) in input.iter().zip(out.iter_mut()) {
        let y2 = eq3_step_primal_f32(x, p, st);
        *dst = softclip_cubic_primal_deriv(y2 * drive).0;
    }
}

fn make_b5_target_eq() -> Eq3F32Params {
    Eq3F32Params {
        s0: BiquadF32Params {
            b0: 1.18,
            b1: -0.92,
            b2: 0.34,
            a1: -0.82,
            a2: 0.36,
        },
        s1: BiquadF32Params {
            b0: 0.86,
            b1: 0.24,
            b2: 0.19,
            a1: 0.14,
            a2: 0.22,
        },
        s2: BiquadF32Params {
            b0: 0.94,
            b1: 0.36,
            b2: -0.14,
            a1: 0.28,
            a2: 0.16,
        },
    }
}

fn make_b5_flat_init_eq() -> Eq3F32Params {
    Eq3F32Params {
        s0: BiquadF32Params {
            b0: 1.0,
            b1: -0.35,
            b2: 0.10,
            a1: -0.35,
            a2: 0.10,
        },
        s1: BiquadF32Params {
            b0: 1.0,
            b1: 0.0,
            b2: 0.0,
            a1: 0.0,
            a2: 0.0,
        },
        s2: BiquadF32Params {
            b0: 1.0,
            b1: 0.25,
            b2: 0.08,
            a1: 0.25,
            a2: 0.08,
        },
    }
}

fn fill_b5_excitation_block(rng: &mut FaustNoise, phase: &mut f32, buf: &mut [f32; 128]) {
    for sample in buf.iter_mut() {
        let n = rng.next_f32();
        let p = *phase;
        let tri = if p < 0.5 {
            p * 4.0 - 1.0
        } else {
            3.0 - p * 4.0
        };
        let mut np = p + 0.004_583_333_f32;
        if np >= 1.0 {
            np -= 1.0;
        }
        *phase = np;
        *sample = n * 0.42 + tri * 0.18;
    }
}

fn eval_b5_block_mse_f64_with_delta(
    input: &[f32],
    target: &[f32],
    p: &Eq3F32Params,
    drive: f32,
    param_idx: Option<(usize, f64)>,
) -> f64 {
    let mut coeffs = [
        p.s0.b0 as f64,
        p.s0.b1 as f64,
        p.s0.b2 as f64,
        p.s0.a1 as f64,
        p.s0.a2 as f64,
        p.s1.b0 as f64,
        p.s1.b1 as f64,
        p.s1.b2 as f64,
        p.s1.a1 as f64,
        p.s1.a2 as f64,
        p.s2.b0 as f64,
        p.s2.b1 as f64,
        p.s2.b2 as f64,
        p.s2.a1 as f64,
        p.s2.a2 as f64,
    ];
    if let Some((idx, delta)) = param_idx {
        coeffs[idx] += delta;
    }
    let d = drive as f64;
    let mut s1_0 = 0.0_f64;
    let mut s2_0 = 0.0_f64;
    let mut s1_1 = 0.0_f64;
    let mut s2_1 = 0.0_f64;
    let mut s1_2 = 0.0_f64;
    let mut s2_2 = 0.0_f64;
    let mut sum = 0.0_f64;
    for (&x_f32, &t_f32) in input.iter().zip(target.iter()) {
        let x = x_f32 as f64;
        let y0 = coeffs[0] * x + s1_0;
        s1_0 = coeffs[1] * x - coeffs[3] * y0 + s2_0;
        s2_0 = coeffs[2] * x - coeffs[4] * y0;

        let y1 = coeffs[5] * y0 + s1_1;
        s1_1 = coeffs[6] * y0 - coeffs[8] * y1 + s2_1;
        s2_1 = coeffs[7] * y0 - coeffs[9] * y1;

        let y2 = coeffs[10] * y1 + s1_2;
        s1_2 = coeffs[11] * y1 - coeffs[13] * y2 + s2_2;
        s2_2 = coeffs[12] * y1 - coeffs[14] * y2;

        let u = y2 * d;
        let y_sat = if (-1.0..=1.0).contains(&u) {
            u - (u * u * u) / 3.0
        } else if u > 1.0 {
            2.0 / 3.0
        } else {
            -2.0 / 3.0
        };
        let e = y_sat - (t_f32 as f64);
        sum += e * e;
    }
    sum / (input.len() as f64)
}

fn eval_b5_validation_mse(
    target_eq: &Eq3F32Params,
    learned_eq: &Eq3F32Params,
    drive: f32,
    seed: i32,
) -> f64 {
    let mut rng = FaustNoise::new(seed);
    let mut phase = 0.13_f32;
    let mut st_t = Eq3PrimalState::default();
    let mut st_l = Eq3PrimalState::default();
    let mut inp = [0.0_f32; 128];
    let mut sum_sq = 0.0_f64;
    for _ in 0..32 {
        fill_b5_excitation_block(&mut rng, &mut phase, &mut inp);
        for &x in &inp {
            let yt = softclip_cubic_primal_deriv(eq3_step_primal_f32(x, target_eq, &mut st_t) * drive).0;
            let yl = softclip_cubic_primal_deriv(eq3_step_primal_f32(x, learned_eq, &mut st_l) * drive).0;
            let e = (yl as f64) - (yt as f64);
            sum_sq += e * e;
        }
    }
    sum_sq / 4096.0
}

#[test]
fn eq3_softclip_grad_zero_ulp_parity_and_finite_diff() {
    // 1. Standalone softclip_cubic_primal_deriv & softclip_dual16_chain checks
    let (y0, dy0) = softclip_cubic_primal_deriv(0.0);
    assert_eq!(y0, 0.0);
    assert_eq!(dy0, 1.0);

    let (yp, dyp) = softclip_cubic_primal_deriv(1.5);
    assert_eq!(yp, 0.666_666_7_f32);
    assert_eq!(dyp, 0.0);

    let (yn, dyn_) = softclip_cubic_primal_deriv(-2.5);
    assert_eq!(yn, -0.666_666_7_f32);
    assert_eq!(dyn_, 0.0);

    let (ynan, dynan) = softclip_cubic_primal_deriv(f32::NAN);
    assert_eq!(ynan, 0.0);
    assert_eq!(dynan, 0.0);

    let (yinf, dyinf) = softclip_cubic_primal_deriv(f32::INFINITY);
    assert_eq!(yinf, 0.666_666_7_f32);
    assert_eq!(dyinf, 0.0);

    let drive = 1.25_f32;
    let test_dual = [
        0.52_f32, 0.1, -0.2, 0.3, -0.4, 0.5, -0.15, 0.25, -0.35, 0.45, -0.55, 0.12, -0.22, 0.32,
        -0.42, 0.62,
    ];
    let chain = softclip_dual16_chain(&test_dual, drive);
    let (sc_y, sc_dy) = softclip_cubic_primal_deriv(test_dual[0] * drive);
    assert_eq!(chain[0].to_bits(), sc_y.to_bits());
    for l in 1..16 {
        let exp = test_dual[l] * (drive * sc_dy);
        assert_eq!(chain[l].to_bits(), exp.to_bits());
    }

    // 2. 0-ULP parity across scalar, dispatch, AVX2, and AVX-512 for multiple block lengths
    let target_eq = make_b5_target_eq();
    let probe_eq = Eq3F32Params {
        s0: BiquadF32Params { b0: 1.05, b1: -0.60, b2: 0.20, a1: -0.55, a2: 0.25 },
        s1: BiquadF32Params { b0: 0.95, b1: 0.12, b2: 0.08, a1: 0.08, a2: 0.12 },
        s2: BiquadF32Params { b0: 0.98, b1: 0.18, b2: -0.05, a1: 0.15, a2: 0.10 },
    };

    for &len in &[0usize, 1, 128, 131] {
        let mut rng = FaustNoise::new(424_242);
        let input: Vec<f32> = (0..len).map(|_| rng.next_f32() * 0.65).collect();
        let mut target = vec![0.0_f32; len];
        let mut st_tgt = Eq3PrimalState::default();
        eq3_softclip_primal_block_f32(&input, &target_eq, drive, &mut st_tgt, &mut target);

        let mut ad_sc = Eq3Dual16Ad::new(&probe_eq);
        let mut out_sc = vec![0.0_f32; len];
        let mut grad_sc = [0.0_f32; 15];
        let mse_sc = ad_sc.process_block_softclip_grad_scalar(
            &input,
            &target,
            drive,
            &mut out_sc,
            &mut grad_sc,
        );

        let mut ad_dp = Eq3Dual16Ad::new(&probe_eq);
        let mut out_dp = vec![0.0_f32; len];
        let mut grad_dp = [0.0_f32; 15];
        let mse_dp = ad_dp.process_block_softclip_grad(
            &input,
            &target,
            drive,
            &mut out_dp,
            &mut grad_dp,
        );

        assert_eq!(mse_sc.to_bits(), mse_dp.to_bits(), "dispatch MSE mismatch at len={len}");
        for i in 0..len {
            assert_eq!(out_sc[i].to_bits(), out_dp[i].to_bits(), "dispatch audio mismatch at len={len} i={i}");
        }
        for k in 0..15 {
            assert_eq!(grad_sc[k].to_bits(), grad_dp[k].to_bits(), "dispatch grad mismatch at len={len} k={k}");
        }
        for i in 0..96 {
            assert_eq!(ad_sc.state[i].to_bits(), ad_dp.state[i].to_bits(), "dispatch state mismatch at len={len} i={i}");
        }

        #[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
        {
            if std::is_x86_feature_detected!("avx2") && std::is_x86_feature_detected!("fma") {
                let mut ad_a2 = Eq3Dual16Ad::new(&probe_eq);
                let mut out_a2 = vec![0.0_f32; len];
                let mut grad_a2 = [0.0_f32; 15];
                let mse_a2 = unsafe {
                    ad_a2.process_block_softclip_grad_avx2(
                        &input,
                        &target,
                        drive,
                        &mut out_a2,
                        &mut grad_a2,
                    )
                };
                assert_eq!(mse_sc.to_bits(), mse_a2.to_bits(), "AVX2 MSE mismatch at len={len}");
                for i in 0..len {
                    assert_eq!(out_sc[i].to_bits(), out_a2[i].to_bits(), "AVX2 audio mismatch at len={len} i={i}");
                }
                for k in 0..15 {
                    assert_eq!(grad_sc[k].to_bits(), grad_a2[k].to_bits(), "AVX2 grad mismatch at len={len} k={k}");
                }
                for i in 0..96 {
                    assert_eq!(ad_sc.state[i].to_bits(), ad_a2.state[i].to_bits(), "AVX2 state mismatch at len={len} i={i}");
                }
            }
            if std::is_x86_feature_detected!("avx512f")
                && std::is_x86_feature_detected!("avx512vl")
                && std::is_x86_feature_detected!("fma")
            {
                let mut ad_512 = Eq3Dual16Ad::new(&probe_eq);
                let mut out_512 = vec![0.0_f32; len];
                let mut grad_512 = [0.0_f32; 15];
                let mse_512 = unsafe {
                    ad_512.process_block_softclip_grad_avx512(
                        &input,
                        &target,
                        drive,
                        &mut out_512,
                        &mut grad_512,
                    )
                };
                assert_eq!(mse_sc.to_bits(), mse_512.to_bits(), "AVX-512 MSE mismatch at len={len}");
                for i in 0..len {
                    assert_eq!(out_sc[i].to_bits(), out_512[i].to_bits(), "AVX-512 audio mismatch at len={len} i={i}");
                }
                for k in 0..15 {
                    assert_eq!(grad_sc[k].to_bits(), grad_512[k].to_bits(), "AVX-512 grad mismatch at len={len} k={k}");
                }
                for i in 0..96 {
                    assert_eq!(ad_sc.state[i].to_bits(), ad_512.state[i].to_bits(), "AVX-512 state mismatch at len={len} i={i}");
                }
            }
        }
    }

    // 3. Central finite-difference 15-parameter gradient check in f64 (< 1e-3 max_rel_err)
    let mut fd_rng = FaustNoise::new(424_242);
    let mut fd_phase = 0.0_f32;
    let mut fd_inp = [0.0_f32; 128];
    let mut fd_tgt = [0.0_f32; 128];
    let mut fd_out = [0.0_f32; 128];
    fill_b5_excitation_block(&mut fd_rng, &mut fd_phase, &mut fd_inp);
    let mut st_tgt = Eq3PrimalState::default();
    eq3_softclip_primal_block_f32(&fd_inp, &target_eq, drive, &mut st_tgt, &mut fd_tgt);

    let mut ad = Eq3Dual16Ad::new(&probe_eq);
    let mut grad_ad = [0.0_f32; 15];
    let mse_ad = ad.process_block_softclip_grad(&fd_inp, &fd_tgt, drive, &mut fd_out, &mut grad_ad);
    let mse_ref = eval_b5_block_mse_f64_with_delta(&fd_inp, &fd_tgt, &probe_eq, drive, None);
    assert!(
        ((mse_ad as f64) - mse_ref).abs() < 1e-5,
        "MSE mismatch: ad={mse_ad} ref={mse_ref}"
    );

    let eps = 1.0e-5_f64;
    let mut max_rel_err = 0.0_f64;
    for (k, &g_ad_f32) in grad_ad.iter().enumerate() {
        let l_plus =
            eval_b5_block_mse_f64_with_delta(&fd_inp, &fd_tgt, &probe_eq, drive, Some((k, eps)));
        let l_minus =
            eval_b5_block_mse_f64_with_delta(&fd_inp, &fd_tgt, &probe_eq, drive, Some((k, -eps)));
        let g_fd = (l_plus - l_minus) / (2.0 * eps);
        let g_ad = g_ad_f32 as f64;
        let abs_err = (g_ad - g_fd).abs();
        let rel_err = abs_err / g_fd.abs().max(1.0e-4);
        max_rel_err = max_rel_err.max(rel_err);
    }
    println!("  [B5] 15-param softclip central-FD max_rel_err = {max_rel_err:.3e} (< 1e-3)");
    assert!(
        max_rel_err < 1.0e-3,
        "central-FD 15-param gradient check exceeded 1e-3: max_rel_err={max_rel_err:e}"
    );
}

#[test]
fn diff_eq_optimizer_adversarial_nan_inf_and_extreme_poles() {
    assert_eq!(core::mem::align_of::<DiffEqOptimizer>(), 64);

    // 1. project_jury_f32_safe guarantees strict AnTT dyadic bounds on any input
    for &(a1, a2) in &[
        (f32::NAN, f32::NAN),
        (f32::NAN, f32::INFINITY),
        (f32::NEG_INFINITY, f32::INFINITY),
        (f32::INFINITY, f32::NEG_INFINITY),
        (-5.0_f32, 3.0_f32),
        (10.0_f32, -10.0_f32),
        (1.99_f32, 0.98_f32),
        (-1.99_f32, 0.98_f32),
        (0.5_f32, -0.99_f32),
        (-0.82_f32, 0.36_f32),
    ] {
        let (pa1, pa2) = project_jury_f32_safe(a1, a2);
        assert!(pa1.is_finite() && pa2.is_finite());
        assert!(pa2.abs() <= JURY_R_SAFE_F32);
        assert!(
            pa1.abs() <= (1.0_f32 + pa2) - (JURY_EPS_GUARD_F32 * 0.5_f32),
            "AnTT dyadic margin violated for ({a1}, {a2}) -> ({pa1}, {pa2})"
        );
        assert!(is_jury_stable_f32(pa1, pa2));
    }

    // 2. DiffEqOptimizer::new projects extreme/NaN/Inf initial params immediately
    let poison_init = Eq3F32Params {
        s0: BiquadF32Params {
            b0: f32::NAN,
            b1: f32::INFINITY,
            b2: f32::NEG_INFINITY,
            a1: f32::NAN,
            a2: 12.0,
        },
        s1: BiquadF32Params {
            b0: 99.0,
            b1: -99.0,
            b2: 1.5,
            a1: -8.0,
            a2: -4.0,
        },
        s2: BiquadF32Params {
            b0: 1.0,
            b1: f32::NAN,
            b2: 2.0,
            a1: f32::INFINITY,
            a2: f32::NEG_INFINITY,
        },
    };
    let adv_grad = [
        f32::NAN,
        f32::INFINITY,
        f32::NEG_INFINITY,
        1.0e20,
        -1.0e20,
        f32::NAN,
        f32::INFINITY,
        f32::NEG_INFINITY,
        1.0e38,
        -1.0e38,
        f32::NAN,
        f32::INFINITY,
        f32::NEG_INFINITY,
        -1.0e20,
        1.0e20,
    ];

    for use_adam in [true, false] {
        let cfg = if use_adam {
            DiffEqAdamConfig::default_adam(0.05, 1.25)
        } else {
            DiffEqAdamConfig::default_sgd_momentum(0.05, 1.25)
        };
        let mut opt = DiffEqOptimizer::new(poison_init, cfg);
        assert!(opt.params.is_jury_stable());
        for b in [
            opt.params.s0.b0,
            opt.params.s0.b1,
            opt.params.s0.b2,
            opt.params.s1.b0,
            opt.params.s1.b1,
            opt.params.s1.b2,
            opt.params.s2.b0,
            opt.params.s2.b1,
            opt.params.s2.b2,
        ] {
            assert!(b.is_finite() && b.abs() <= FEEDFORWARD_MAX_F32);
        }

        // Apply adversarial gradients + corrupted config values
        opt.cfg.lr = f32::NAN;
        opt.cfg.beta1 = f32::INFINITY;
        opt.cfg.beta2 = -2.0;
        opt.cfg.eps = f32::NAN;
        for step in 1..=8u64 {
            opt.update_from_grad(&adv_grad);
            assert_eq!(opt.step, step);
            assert!(opt.params.is_jury_stable());
            for k in 0..15 {
                assert!(opt.m[k].is_finite() && opt.m[k].abs() <= ADAM_M_MAX_F32);
                assert!(opt.v[k].is_finite() && opt.v[k] >= 0.0 && opt.v[k] <= ADAM_V_MAX_F32);
            }
        }
        // Verify 29-write incremental update kept coeffs synchronized with params
        assert_eq!(opt.ad.coeffs, Eq3Dual16Coeffs::from_params(&opt.params));
    }
}

#[test]
fn diff_eq_optimizer_live_tone_matching_1500_blocks_zero_alloc() {
    const ADAPT_BLOCKS: usize = 1_500;
    let target_eq = make_b5_target_eq();
    let init_eq = make_b5_flat_init_eq();
    let drive = 1.25_f32;
    assert!(target_eq.is_jury_stable());
    assert!(init_eq.is_jury_stable());

    let init_val_mse = eval_b5_validation_mse(&target_eq, &init_eq, drive, 99_991);
    let mut opt = DiffEqOptimizer::new(init_eq, DiffEqAdamConfig::default_adam(0.015, drive));
    let mut st_tgt = Eq3PrimalState::default();
    let mut rng = FaustNoise::new(1337);
    let mut phase = 0.0_f32;
    let mut inp = [0.0_f32; 128];
    let mut tgt = [0.0_f32; 128];
    let mut out = [0.0_f32; 128];

    let mut jury_violations = 0usize;
    let mut nan_inf_samples = 0usize;

    let allocs = measure_allocs(|| {
        for blk in 0..ADAPT_BLOCKS {
            if blk == 900 {
                opt.cfg.lr = 0.005;
            } else if blk == 1250 {
                opt.cfg.lr = 0.0015;
            }
            fill_b5_excitation_block(&mut rng, &mut phase, &mut inp);
            eq3_softclip_primal_block_f32(&inp, &target_eq, drive, &mut st_tgt, &mut tgt);
            let blk_mse = opt.step_block(&inp, &tgt, &mut out);
            assert!(blk_mse.is_finite());
            if !opt.params.is_jury_stable() {
                jury_violations += 1;
            }
            for &s in &out {
                if !s.is_finite() {
                    nan_inf_samples += 1;
                }
            }
        }
    });

    let final_val_mse = eval_b5_validation_mse(&target_eq, &opt.params, drive, 99_991);
    let mse_reduction = init_val_mse / final_val_mse.max(1.0e-18);
    let db_drop = 10.0 * mse_reduction.log10();

    println!(
        "  [B5] Live 1500-block tone-matching: val_mse {init_val_mse:.6e} -> {final_val_mse:.6e} \
         ({mse_reduction:.1}x / +{db_drop:.2} dB drop, jury_violations={jury_violations}, \
         nan_inf={nan_inf_samples}, rt_allocs={allocs})"
    );

    assert_eq!(allocs, 0, "DiffEqOptimizer::step_block must perform 0 RT heap allocations");
    assert_eq!(jury_violations, 0, "must preserve 100% Jury stability across all 1500 blocks");
    assert_eq!(nan_inf_samples, 0, "must produce 0 NaN/Inf audio samples");
    assert_eq!(opt.step, ADAPT_BLOCKS as u64);
    assert!(
        mse_reduction > 100.0,
        "expected >100x MSE reduction, got {mse_reduction:.2}x ({db_drop:.2} dB)"
    );

    // Projected-SGD with momentum sanity check (200 blocks, 0 allocs)
    let mut sgd_opt =
        DiffEqOptimizer::new(init_eq, DiffEqAdamConfig::default_sgd_momentum(0.08, drive));
    let mut st_tgt_sgd = Eq3PrimalState::default();
    let mut rng_sgd = FaustNoise::new(777);
    let mut ph_sgd = 0.0_f32;
    let sgd_allocs = measure_allocs(|| {
        for _ in 0..200 {
            fill_b5_excitation_block(&mut rng_sgd, &mut ph_sgd, &mut inp);
            eq3_softclip_primal_block_f32(&inp, &target_eq, drive, &mut st_tgt_sgd, &mut tgt);
            let _ = sgd_opt.step_block(&inp, &tgt, &mut out);
            assert!(sgd_opt.params.is_jury_stable());
        }
    });
    assert_eq!(sgd_allocs, 0);
    let sgd_val_mse = eval_b5_validation_mse(&target_eq, &sgd_opt.params, drive, 99_991);
    assert!(sgd_val_mse < init_val_mse);
}
