//! Native Rust DSP (`--target rust`) code generator for functional Signal Graph IR.
//!
//! Emits the exact `pub struct Dsp` public API contract (1:1 compatible with `NativeDsp`,
//! `Engine`, `PanelLink`, and zero-allocation audio threads) across all compilation modes:
//! `Unoptimized`, `NormalizedScalar`, `Optimized` (0-ULP `-vec` chunk splitting + isolated SoA lanes),
//! and `FastMath` (opt-in Lookahead-4 Hillis-Steele 1-pole IIR + Linear State-Space SVF + FMA + faithful `sin`/`cos`).

use std::collections::{HashMap, HashSet};
use std::fmt::Write as _;

use crate::VERSION;
use crate::ir::Program;
use crate::native_dsp::{
    DspProbes, MIDI_RUNTIME_SRC, NUMERIC_HELPERS_SRC, NativeParamMeta, RUST_DSP_HEADER_MARKER,
};
use crate::rust_target::f64_lit;

use super::faithful_math::{FaithfulMathFlags, emit_faithful_math_prelude};
use super::lookahead_1p::{CoeffExpr, Lookahead1pPlan};
use super::lookahead_bq::{LookaheadBqBlockOutput, LookaheadBqPlan, LookaheadBqStageOutput};
use super::{
    BinaryOp, ChunkSchedule, CompiledGraph, DelayPlan, DelayStorage, FftWindow, FmaPlan,
    LinearOutputForm, LoopStage, MathFn1, MathFn2, MidiSignal, MidiUsage, Rate, RecGroupId, SigId,
    SigNode, SignalGraph, SoaLaneGroup, TailReportIr, TapKind, UnaryOp, VecCoeffExpr,
    VoiceMidiField,
};

fn midi_signal_rust_field(sig: MidiSignal, usage: &MidiUsage) -> String {
    match sig {
        MidiSignal::MonoGate => "self.fn_midi_mono_gate".to_string(),
        MidiSignal::MonoNote => "self.fn_midi_mono_note".to_string(),
        MidiSignal::MonoFreq => "self.fn_midi_mono_freq".to_string(),
        MidiSignal::MonoVelocity => "self.fn_midi_mono_vel".to_string(),
        MidiSignal::MonoTrigger => "self.fn_midi_mono_trig".to_string(),
        MidiSignal::Bend => "self.fn_midi_bend".to_string(),
        MidiSignal::Aftertouch => "self.fn_midi_aftertouch".to_string(),
        MidiSignal::Cc(cc) => {
            let slot = usage.cc_slot(cc).expect("used CC registered in MidiUsage");
            format!("self.fn_midi_cc[{slot}]")
        }
        MidiSignal::Voice { voice, field } => match field {
            VoiceMidiField::Gate => format!("self.fn_midi_v_gate[{voice}]"),
            VoiceMidiField::Note => format!("self.fn_midi_v_note[{voice}]"),
            VoiceMidiField::Freq => format!("self.fn_midi_v_freq[{voice}]"),
            VoiceMidiField::Velocity => format!("self.fn_midi_v_vel[{voice}]"),
            VoiceMidiField::Trigger => format!("self.fn_midi_v_trig[{voice}]"),
        },
    }
}

const FUNCTIONAL_HELPERS_SRC: &str = r#"#[inline]
fn gedk_log2(x: f64) -> f64 {
    if x > 0.0_f64 { f64::log2(x) } else { 0.0_f64 }
}
#[inline]
fn gedk_truthy(x: f64) -> bool {
    x != 0.0_f64 && !x.is_nan()
}
#[inline]
fn gedk_sat_idx(x: f64, upper: usize) -> usize {
    if !x.is_finite() {
        0
    } else {
        let t = f64::trunc(x);
        if t <= 0.0_f64 {
            0
        } else {
            let u = upper as f64;
            if t >= u { upper } else { t as usize }
        }
    }
}
#[inline]
fn gedk_tap_idx(x: f64, len: usize) -> Option<usize> {
    if !x.is_finite() {
        return None;
    }
    let t = f64::trunc(x);
    if t < 0.0_f64 || t >= (len as f64) {
        None
    } else {
        Some(t as usize)
    }
}
#[inline]
fn gedk_audio_read(bytes: &[u8], frames: usize, chs: usize, frame: f64, ch: f64) -> f64 {
    if !frame.is_finite() || !ch.is_finite() {
        return 0.0_f64;
    }
    let fi = f64::trunc(frame);
    let ci = f64::trunc(ch);
    if fi < 0.0_f64 || fi >= (frames as f64) || ci < 0.0_f64 || ci >= (chs as f64) {
        return 0.0_f64;
    }
    let off = ((fi as usize) * chs + (ci as usize)) * 4;
    if off + 4 > bytes.len() {
        return 0.0_f64;
    }
    f32::from_le_bytes([bytes[off], bytes[off + 1], bytes[off + 2], bytes[off + 3]]) as f64
}
"#;

const FUNCTIONAL_FFT_SRC: &str = r#"fn gedk_fn_radix2_complex_fft(re: &mut [f64], im: &mut [f64]) {
    let n = re.len();
    let mut j = 0usize;
    for i in 1..n {
        let mut bit = n >> 1;
        while (j & bit) != 0 {
            j ^= bit;
            bit >>= 1;
        }
        j ^= bit;
        if i < j {
            re.swap(i, j);
            im.swap(i, j);
        }
    }
    let mut len = 2usize;
    while len <= n {
        let half = len >> 1;
        let ang = -2.0_f64 * std::f64::consts::PI / (len as f64);
        let wlen_re = f64::cos(ang);
        let wlen_im = f64::sin(ang);
        let mut i = 0usize;
        while i < n {
            let mut w_re = 1.0_f64;
            let mut w_im = 0.0_f64;
            for k in 0..half {
                let u = i + k;
                let v = u + half;
                let u_re = re[u];
                let u_im = im[u];
                let v_re = re[v] * w_re - im[v] * w_im;
                let v_im = re[v] * w_im + im[v] * w_re;
                re[u] = u_re + v_re;
                im[u] = u_im + v_im;
                re[v] = u_re - v_re;
                im[v] = u_im - v_im;
                let nw_re = w_re * wlen_re - w_im * wlen_im;
                let nw_im = w_re * wlen_im + w_im * wlen_re;
                w_re = nw_re;
                w_im = nw_im;
            }
            i += len;
        }
        len <<= 1;
    }
}

#[allow(clippy::too_many_arguments)]
fn gedk_fn_fft_magnitude(
    ring: &[f64],
    wpos: usize,
    window: &[f64],
    fft_re: &mut [f64],
    fft_im: &mut [f64],
    smoothed: &mut [f64],
    out: &mut [f64],
    seeded: &mut bool,
    raw_alpha: f64,
    scale_dc: f64,
    scale_ac: f64,
    is_rect: bool,
    db: bool,
    floor: f64,
) {
    let size = ring.len();
    let half = size >> 1;
    let mask = size - 1;
    if is_rect {
        for m in 0..half {
            let n0 = m << 1;
            fft_re[m] = ring[(wpos + n0) & mask];
            fft_im[m] = ring[(wpos + n0 + 1) & mask];
        }
    } else {
        for m in 0..half {
            let n0 = m << 1;
            fft_re[m] = ring[(wpos + n0) & mask] * window[n0];
            fft_im[m] = ring[(wpos + n0 + 1) & mask] * window[n0 + 1];
        }
    }
    gedk_fn_radix2_complex_fft(fft_re, fft_im);

    let alpha = if raw_alpha.is_finite() {
        raw_alpha.clamp(0.0_f64, 0.999999999999_f64)
    } else {
        0.0_f64
    };
    let one_minus_a = 1.0_f64 - alpha;
    let was_seeded = *seeded;

    // DC bin (k = 0); Nyquist (`fft_re[0] - fft_im[0]`) is omitted.
    let mag0 = (fft_re[0] + fft_im[0]).abs() * scale_dc;
    let sm0 = if was_seeded {
        alpha * smoothed[0] + one_minus_a * mag0
    } else {
        mag0
    };
    smoothed[0] = sm0;
    out[0] = if db {
        let m = if sm0 > 1e-6_f64 { sm0 } else { 1e-6_f64 };
        let v = 20.0_f64 * f64::log10(m);
        if v > floor { v } else { floor }
    } else {
        sm0
    };

    // AC bins (k = 1 .. half - 1).
    let two_pi_over_size = 2.0_f64 * std::f64::consts::PI / (size as f64);
    for k in 1..half {
        let rk = fft_re[k];
        let ik = fft_im[k];
        let rnk = fft_re[half - k];
        let ink = fft_im[half - k];
        let e_re = 0.5_f64 * (rk + rnk);
        let e_im = 0.5_f64 * (ik - ink);
        let o_re = 0.5_f64 * (ik + ink);
        let o_im = 0.5_f64 * (rnk - rk);
        let ang = two_pi_over_size * (k as f64);
        let w_re = f64::cos(ang);
        let w_im = -f64::sin(ang);
        let x_re = e_re + w_re * o_re - w_im * o_im;
        let x_im = e_im + w_re * o_im + w_im * o_re;
        let mag = f64::sqrt(x_re * x_re + x_im * x_im) * scale_ac;
        let sm = if was_seeded {
            alpha * smoothed[k] + one_minus_a * mag
        } else {
            mag
        };
        smoothed[k] = sm;
        out[k] = if db {
            let m = if sm > 1e-6_f64 { sm } else { 1e-6_f64 };
            let v = 20.0_f64 * f64::log10(m);
            if v > floor { v } else { floor }
        } else {
            sm
        };
    }
    *seeded = true;
}
"#;

const LOOKAHEAD_1P_HELPER_SRC: &str = r#"/// Clustered Lookahead-4 Hillis-Steele 1-pole linear recurrence (`FastMath`):
/// computes `y[t] = a * y[t-1] + b * inp[t]` for `0 <= t < min(inp.len(), out.len())`
/// with 1 scalar loop-carried FMA per 4 samples and a clean `n % 4` scalar tail.
#[inline(always)]
fn gedk_one_pole_la4_hs_f64_impl<const HW_FMA: bool>(
    a: f64,
    b: f64,
    mut y_prev: f64,
    inp: &[f64],
    out: &mut [f64],
) -> f64 {
    #[inline(always)]
    fn fma<const HW: bool>(x: f64, y: f64, z: f64) -> f64 {
        if HW { x.mul_add(y, z) } else { x * y + z }
    }
    let n = inp.len().min(out.len());
    let a2 = a * a;
    let a3 = a2 * a;
    let a4 = a2 * a2;
    let mut idx = 0usize;
    if a4.is_finite() && a3.is_finite() && a2.is_finite() && b.is_finite() {
        let mut in_chunks = inp[..n].chunks_exact(4);
        let mut out_chunks = out[..n].chunks_exact_mut(4);
        for (xc, yc) in in_chunks.by_ref().zip(out_chunks.by_ref()) {
            let s0_0 = b * xc[0];
            let s0_1 = b * xc[1];
            let s0_2 = b * xc[2];
            let s0_3 = b * xc[3];
            let s1_0 = s0_0;
            let s1_1 = fma::<HW_FMA>(a, s0_0, s0_1);
            let s1_2 = fma::<HW_FMA>(a, s0_1, s0_2);
            let s1_3 = fma::<HW_FMA>(a, s0_2, s0_3);
            let p0 = s1_0;
            let p1 = s1_1;
            let p2 = fma::<HW_FMA>(a2, s1_0, s1_2);
            let p3 = fma::<HW_FMA>(a2, s1_1, s1_3);
            let yp = y_prev;
            yc[0] = fma::<HW_FMA>(a, yp, p0);
            yc[1] = fma::<HW_FMA>(a2, yp, p1);
            yc[2] = fma::<HW_FMA>(a3, yp, p2);
            let y3 = fma::<HW_FMA>(a4, yp, p3);
            yc[3] = y3;
            y_prev = y3;
        }
        idx = n - (n & 3);
    }
    for i in idx..n {
        y_prev = fma::<HW_FMA>(a, y_prev, b * inp[i]);
        out[i] = y_prev;
    }
    y_prev
}

#[inline(never)]
fn gedk_one_pole_la4_hs_f64(
    a: f64,
    b: f64,
    y_prev: f64,
    inp: &[f64],
    out: &mut [f64],
) -> f64 {
    #[cfg(all(
        target_arch = "x86_64",
        target_feature = "avx512f",
        target_feature = "avx512vl",
        target_feature = "fma"
    ))]
    {
        return gedk_one_pole_la4_hs_f64_impl::<true>(a, b, y_prev, inp, out);
    }

    #[cfg(all(
        target_arch = "x86_64",
        not(all(
            target_feature = "avx512f",
            target_feature = "avx512vl",
            target_feature = "fma"
        ))
    ))]
    {
        #[target_feature(enable = "avx512f,avx512vl,fma")]
        #[inline(never)]
        unsafe fn run_avx512(a: f64, b: f64, y_prev: f64, inp: &[f64], out: &mut [f64]) -> f64 {
            gedk_one_pole_la4_hs_f64_impl::<true>(a, b, y_prev, inp, out)
        }
        #[target_feature(enable = "avx2,fma")]
        #[inline(never)]
        unsafe fn run_avx2(a: f64, b: f64, y_prev: f64, inp: &[f64], out: &mut [f64]) -> f64 {
            gedk_one_pole_la4_hs_f64_impl::<true>(a, b, y_prev, inp, out)
        }
        if std::is_x86_feature_detected!("avx512f")
            && std::is_x86_feature_detected!("avx512vl")
            && std::is_x86_feature_detected!("fma")
        {
            return unsafe { run_avx512(a, b, y_prev, inp, out) };
        }
        if std::is_x86_feature_detected!("avx2") && std::is_x86_feature_detected!("fma") {
            return unsafe { run_avx2(a, b, y_prev, inp, out) };
        }
    }

    #[cfg(not(all(
        target_arch = "x86_64",
        target_feature = "avx512f",
        target_feature = "avx512vl",
        target_feature = "fma"
    )))]
    {
        #[cfg(target_feature = "fma")]
        {
            gedk_one_pole_la4_hs_f64_impl::<true>(a, b, y_prev, inp, out)
        }
        #[cfg(not(target_feature = "fma"))]
        {
            gedk_one_pole_la4_hs_f64_impl::<false>(a, b, y_prev, inp, out)
        }
    }
}
"#;

const LOOKAHEAD_BQ_HELPER_SRC: &str = r#"/// Precomputed 32-byte-aligned Lookahead-4 Block-State-Space coefficients (`FastMath`):
/// realizes `s[t+1] = M * s[t] + g * inp[t]`, `out[t] = c0 * s0[t] + c1 * s1[t] + d * inp[t]`.
#[repr(C, align(32))]
struct GedkBqLa4Coeffs {
    h0: [f64; 4],
    h1: [f64; 4],
    h2: [f64; 4],
    h3: [f64; 4],
    o0: [f64; 4],
    o1: [f64; 4],
    p3: [f64; 2],
    p2: [f64; 2],
    p1: [f64; 2],
    p0: [f64; 2],
    m4_c0: [f64; 2],
    m4_c1: [f64; 2],
    m00: f64,
    m01: f64,
    m10: f64,
    m11: f64,
    g0: f64,
    g1: f64,
    c0: f64,
    c1: f64,
    d: f64,
    valid: bool,
}

#[allow(clippy::too_many_arguments)]
#[inline]
fn gedk_biquad_ss_la4_coeffs(
    m00: f64,
    m01: f64,
    m10: f64,
    m11: f64,
    g0: f64,
    g1: f64,
    c0: f64,
    c1: f64,
    d: f64,
) -> GedkBqLa4Coeffs {
    let m2_00 = m00 * m00 + m01 * m10;
    let m2_01 = m00 * m01 + m01 * m11;
    let m2_10 = m10 * m00 + m11 * m10;
    let m2_11 = m10 * m01 + m11 * m11;

    let m3_00 = m00 * m2_00 + m01 * m2_10;
    let m3_01 = m00 * m2_01 + m01 * m2_11;
    let m3_10 = m10 * m2_00 + m11 * m2_10;
    let m3_11 = m10 * m2_01 + m11 * m2_11;

    let m4_00 = m2_00 * m2_00 + m2_01 * m2_10;
    let m4_01 = m2_00 * m2_01 + m2_01 * m2_11;
    let m4_10 = m2_10 * m2_00 + m2_11 * m2_10;
    let m4_11 = m2_10 * m2_01 + m2_11 * m2_11;

    let p0_0 = g0;
    let p0_1 = g1;
    let p1_0 = m00 * p0_0 + m01 * p0_1;
    let p1_1 = m10 * p0_0 + m11 * p0_1;
    let p2_0 = m00 * p1_0 + m01 * p1_1;
    let p2_1 = m10 * p1_0 + m11 * p1_1;
    let p3_0 = m00 * p2_0 + m01 * p2_1;
    let p3_1 = m10 * p2_0 + m11 * p2_1;

    let ir0 = d;
    let ir1 = c0 * p0_0 + c1 * p0_1;
    let ir2 = c0 * p1_0 + c1 * p1_1;
    let ir3 = c0 * p2_0 + c1 * p2_1;

    let o0 = [
        c0,
        c0 * m00 + c1 * m10,
        c0 * m2_00 + c1 * m2_10,
        c0 * m3_00 + c1 * m3_10,
    ];
    let o1 = [
        c1,
        c0 * m01 + c1 * m11,
        c0 * m2_01 + c1 * m2_11,
        c0 * m3_01 + c1 * m3_11,
    ];

    let valid = m4_00.is_finite()
        && m4_01.is_finite()
        && m4_10.is_finite()
        && m4_11.is_finite()
        && p3_0.is_finite()
        && p3_1.is_finite()
        && p2_0.is_finite()
        && p2_1.is_finite()
        && ir0.is_finite()
        && ir1.is_finite()
        && ir2.is_finite()
        && ir3.is_finite()
        && o0[3].is_finite()
        && o1[3].is_finite();

    GedkBqLa4Coeffs {
        h0: [ir0, ir1, ir2, ir3],
        h1: [0.0_f64, ir0, ir1, ir2],
        h2: [0.0_f64, 0.0_f64, ir0, ir1],
        h3: [0.0_f64, 0.0_f64, 0.0_f64, ir0],
        o0,
        o1,
        p3: [p3_0, p3_1],
        p2: [p2_0, p2_1],
        p1: [p1_0, p1_1],
        p0: [p0_0, p0_1],
        m4_c0: [m4_00, m4_10],
        m4_c1: [m4_01, m4_11],
        m00,
        m01,
        m10,
        m11,
        g0,
        g1,
        c0,
        c1,
        d,
        valid,
    }
}

/// Lookahead-4 Block-State-Space 2-state linear IIR kernel (`FastMath`):
/// advances 4 output samples in parallel per 2×2 state recurrence step with a clean `n % 4` tail.
#[inline(never)]
fn gedk_biquad_ss_la4_f64(
    c: &GedkBqLa4Coeffs,
    state: &mut [f64; 2],
    inp: &[f64],
    out: &mut [f64],
) {
    let n = inp.len().min(out.len());
    if n == 0 {
        return;
    }
    let mut idx = 0usize;
    if c.valid && n >= 4 {
        let vec_len = n & !3usize;
        #[cfg(target_arch = "x86_64")]
        {
            #[target_feature(enable = "avx512f,avx512vl,fma")]
            #[inline(never)]
            unsafe fn run_avx512(
                c: &GedkBqLa4Coeffs,
                state: &mut [f64; 2],
                inp: &[f64],
                out: &mut [f64],
                vec_len: usize,
            ) {
                use std::arch::x86_64::{
                    _mm_add_pd, _mm_fmadd_pd, _mm_loadu_pd, _mm_movedup_pd, _mm_mul_pd,
                    _mm_set1_pd, _mm_storeu_pd, _mm_unpackhi_pd, _mm256_add_pd,
                    _mm256_broadcastsd_pd, _mm256_fmadd_pd, _mm256_load_pd, _mm256_mul_pd,
                    _mm256_set1_pd, _mm256_storeu_pd,
                };
                let vh0 = unsafe { _mm256_load_pd(c.h0.as_ptr()) };
                let vh1 = unsafe { _mm256_load_pd(c.h1.as_ptr()) };
                let vh2 = unsafe { _mm256_load_pd(c.h2.as_ptr()) };
                let vh3 = unsafe { _mm256_load_pd(c.h3.as_ptr()) };
                let vo0 = unsafe { _mm256_load_pd(c.o0.as_ptr()) };
                let vo1 = unsafe { _mm256_load_pd(c.o1.as_ptr()) };
                let vp3 = unsafe { _mm_loadu_pd(c.p3.as_ptr()) };
                let vp2 = unsafe { _mm_loadu_pd(c.p2.as_ptr()) };
                let vp1 = unsafe { _mm_loadu_pd(c.p1.as_ptr()) };
                let vp0 = unsafe { _mm_loadu_pd(c.p0.as_ptr()) };
                let vm0 = unsafe { _mm_loadu_pd(c.m4_c0.as_ptr()) };
                let vm1 = unsafe { _mm_loadu_pd(c.m4_c1.as_ptr()) };
                let mut vs = unsafe { _mm_loadu_pd(state.as_ptr()) };
                let in_ptr = inp.as_ptr();
                let out_ptr = out.as_mut_ptr();
                let mut i = 0usize;
                while i < vec_len {
                    let (u0, u1, u2, u3) = unsafe {
                        (
                            *in_ptr.add(i),
                            *in_ptr.add(i + 1),
                            *in_ptr.add(i + 2),
                            *in_ptr.add(i + 3),
                        )
                    };
                    let s0_dup = _mm_movedup_pd(vs);
                    let s1_dup = _mm_unpackhi_pd(vs, vs);
                    let vx0 = _mm256_broadcastsd_pd(s0_dup);
                    let vx1 = _mm256_broadcastsd_pd(s1_dup);

                    let y01 = _mm256_fmadd_pd(
                        vh1,
                        _mm256_set1_pd(u1),
                        _mm256_mul_pd(vh0, _mm256_set1_pd(u0)),
                    );
                    let y23 = _mm256_fmadd_pd(
                        vh3,
                        _mm256_set1_pd(u3),
                        _mm256_mul_pd(vh2, _mm256_set1_pd(u2)),
                    );
                    let y_in = _mm256_add_pd(y01, y23);
                    let y = _mm256_fmadd_pd(vo1, vx1, _mm256_fmadd_pd(vo0, vx0, y_in));
                    unsafe { _mm256_storeu_pd(out_ptr.add(i), y) };

                    let f01 = _mm_fmadd_pd(vp2, _mm_set1_pd(u1), _mm_mul_pd(vp3, _mm_set1_pd(u0)));
                    let f23 = _mm_fmadd_pd(vp0, _mm_set1_pd(u3), _mm_mul_pd(vp1, _mm_set1_pd(u2)));
                    let f = _mm_add_pd(f01, f23);
                    vs = _mm_fmadd_pd(vm1, s1_dup, _mm_fmadd_pd(vm0, s0_dup, f));
                    i += 4;
                }
                unsafe { _mm_storeu_pd(state.as_mut_ptr(), vs) };
            }

            #[target_feature(enable = "avx2,fma")]
            #[inline(never)]
            unsafe fn run_avx2(
                c: &GedkBqLa4Coeffs,
                state: &mut [f64; 2],
                inp: &[f64],
                out: &mut [f64],
                vec_len: usize,
            ) {
                use std::arch::x86_64::{
                    _mm_add_pd, _mm_fmadd_pd, _mm_loadu_pd, _mm_movedup_pd, _mm_mul_pd,
                    _mm_set1_pd, _mm_storeu_pd, _mm_unpackhi_pd, _mm256_add_pd,
                    _mm256_broadcastsd_pd, _mm256_fmadd_pd, _mm256_load_pd, _mm256_mul_pd,
                    _mm256_set1_pd, _mm256_storeu_pd,
                };
                let vh0 = unsafe { _mm256_load_pd(c.h0.as_ptr()) };
                let vh1 = unsafe { _mm256_load_pd(c.h1.as_ptr()) };
                let vh2 = unsafe { _mm256_load_pd(c.h2.as_ptr()) };
                let vh3 = unsafe { _mm256_load_pd(c.h3.as_ptr()) };
                let vo0 = unsafe { _mm256_load_pd(c.o0.as_ptr()) };
                let vo1 = unsafe { _mm256_load_pd(c.o1.as_ptr()) };
                let vp3 = unsafe { _mm_loadu_pd(c.p3.as_ptr()) };
                let vp2 = unsafe { _mm_loadu_pd(c.p2.as_ptr()) };
                let vp1 = unsafe { _mm_loadu_pd(c.p1.as_ptr()) };
                let vp0 = unsafe { _mm_loadu_pd(c.p0.as_ptr()) };
                let vm0 = unsafe { _mm_loadu_pd(c.m4_c0.as_ptr()) };
                let vm1 = unsafe { _mm_loadu_pd(c.m4_c1.as_ptr()) };
                let mut vs = unsafe { _mm_loadu_pd(state.as_ptr()) };
                let in_ptr = inp.as_ptr();
                let out_ptr = out.as_mut_ptr();
                let mut i = 0usize;
                while i < vec_len {
                    let (u0, u1, u2, u3) = unsafe {
                        (
                            *in_ptr.add(i),
                            *in_ptr.add(i + 1),
                            *in_ptr.add(i + 2),
                            *in_ptr.add(i + 3),
                        )
                    };
                    let s0_dup = _mm_movedup_pd(vs);
                    let s1_dup = _mm_unpackhi_pd(vs, vs);
                    let vx0 = _mm256_broadcastsd_pd(s0_dup);
                    let vx1 = _mm256_broadcastsd_pd(s1_dup);

                    let y01 = _mm256_fmadd_pd(
                        vh1,
                        _mm256_set1_pd(u1),
                        _mm256_mul_pd(vh0, _mm256_set1_pd(u0)),
                    );
                    let y23 = _mm256_fmadd_pd(
                        vh3,
                        _mm256_set1_pd(u3),
                        _mm256_mul_pd(vh2, _mm256_set1_pd(u2)),
                    );
                    let y_in = _mm256_add_pd(y01, y23);
                    let y = _mm256_fmadd_pd(vo1, vx1, _mm256_fmadd_pd(vo0, vx0, y_in));
                    unsafe { _mm256_storeu_pd(out_ptr.add(i), y) };

                    let f01 = _mm_fmadd_pd(vp2, _mm_set1_pd(u1), _mm_mul_pd(vp3, _mm_set1_pd(u0)));
                    let f23 = _mm_fmadd_pd(vp0, _mm_set1_pd(u3), _mm_mul_pd(vp1, _mm_set1_pd(u2)));
                    let f = _mm_add_pd(f01, f23);
                    vs = _mm_fmadd_pd(vm1, s1_dup, _mm_fmadd_pd(vm0, s0_dup, f));
                    i += 4;
                }
                unsafe { _mm_storeu_pd(state.as_mut_ptr(), vs) };
            }

            if std::is_x86_feature_detected!("avx512f")
                && std::is_x86_feature_detected!("avx512vl")
                && std::is_x86_feature_detected!("fma")
            {
                unsafe { run_avx512(c, state, inp, out, vec_len) };
                idx = vec_len;
            } else if std::is_x86_feature_detected!("avx2")
                && std::is_x86_feature_detected!("fma")
            {
                unsafe { run_avx2(c, state, inp, out, vec_len) };
                idx = vec_len;
            }
        }
        if idx == 0 {
            let h0 = c.h0;
            let h1 = c.h1;
            let h2 = c.h2;
            let h3 = c.h3;
            let o0 = c.o0;
            let o1 = c.o1;
            let [p3_0, p3_1] = c.p3;
            let [p2_0, p2_1] = c.p2;
            let [p1_0, p1_1] = c.p1;
            let [p0_0, p0_1] = c.p0;
            let [m4_00, m4_10] = c.m4_c0;
            let [m4_01, m4_11] = c.m4_c1;
            let mut s0 = state[0];
            let mut s1 = state[1];
            let mut in_chunks = inp[..vec_len].chunks_exact(4);
            let mut out_chunks = out[..vec_len].chunks_exact_mut(4);
            for (xc, yc) in in_chunks.by_ref().zip(out_chunks.by_ref()) {
                let u0 = xc[0];
                let u1 = xc[1];
                let u2 = xc[2];
                let u3 = xc[3];
                for k in 0..4 {
                    let y01 = h1[k] * u1 + h0[k] * u0;
                    let y23 = h3[k] * u3 + h2[k] * u2;
                    let y_in = y01 + y23;
                    yc[k] = o1[k] * s1 + (o0[k] * s0 + y_in);
                }
                let f0 = (p2_0 * u1 + p3_0 * u0) + (p0_0 * u3 + p1_0 * u2);
                let f1 = (p2_1 * u1 + p3_1 * u0) + (p0_1 * u3 + p1_1 * u2);
                let ns0 = m4_01 * s1 + (m4_00 * s0 + f0);
                let ns1 = m4_11 * s1 + (m4_10 * s0 + f1);
                s0 = ns0;
                s1 = ns1;
            }
            state[0] = s0;
            state[1] = s1;
            idx = vec_len;
        }
    }

    if idx < n {
        let mut s0 = state[0];
        let mut s1 = state[1];
        for i in idx..n {
            let u = inp[i];
            out[i] = c.c1 * s1 + (c.c0 * s0 + c.d * u);
            let ns0 = c.m01 * s1 + (c.m00 * s0 + c.g0 * u);
            let ns1 = c.m11 * s1 + (c.m10 * s0 + c.g1 * u);
            s0 = ns0;
            s1 = ns1;
        }
        state[0] = s0;
        state[1] = s1;
    }
}
"#;

const LOOKAHEAD_BQ_2OUT_HELPER_SRC: &str = r#"/// Precomputed 32-byte-aligned dual-output Lookahead-4 Block-State-Space coefficients (`FastMath`).
#[repr(C, align(32))]
struct GedkBqLa4DualCoeffs {
    h0_a: [f64; 4],
    h1_a: [f64; 4],
    h2_a: [f64; 4],
    h3_a: [f64; 4],
    o0_a: [f64; 4],
    o1_a: [f64; 4],
    h0_b: [f64; 4],
    h1_b: [f64; 4],
    h2_b: [f64; 4],
    h3_b: [f64; 4],
    o0_b: [f64; 4],
    o1_b: [f64; 4],
    p3: [f64; 2],
    p2: [f64; 2],
    p1: [f64; 2],
    p0: [f64; 2],
    m4_c0: [f64; 2],
    m4_c1: [f64; 2],
    m00: f64,
    m01: f64,
    m10: f64,
    m11: f64,
    g0: f64,
    g1: f64,
    ca0: f64,
    ca1: f64,
    da: f64,
    cb0: f64,
    cb1: f64,
    db: f64,
    valid: bool,
}

#[allow(clippy::too_many_arguments)]
#[inline]
fn gedk_biquad_ss_la4_2out_coeffs(
    m00: f64,
    m01: f64,
    m10: f64,
    m11: f64,
    g0: f64,
    g1: f64,
    ca0: f64,
    ca1: f64,
    da: f64,
    cb0: f64,
    cb1: f64,
    db: f64,
) -> GedkBqLa4DualCoeffs {
    let m2_00 = m00 * m00 + m01 * m10;
    let m2_01 = m00 * m01 + m01 * m11;
    let m2_10 = m10 * m00 + m11 * m10;
    let m2_11 = m10 * m01 + m11 * m11;

    let m3_00 = m00 * m2_00 + m01 * m2_10;
    let m3_01 = m00 * m2_01 + m01 * m2_11;
    let m3_10 = m10 * m2_00 + m11 * m2_10;
    let m3_11 = m10 * m2_01 + m11 * m2_11;

    let m4_00 = m2_00 * m2_00 + m2_01 * m2_10;
    let m4_01 = m2_00 * m2_01 + m2_01 * m2_11;
    let m4_10 = m2_10 * m2_00 + m2_11 * m2_10;
    let m4_11 = m2_10 * m2_01 + m2_11 * m2_11;

    let p0_0 = g0;
    let p0_1 = g1;
    let p1_0 = m00 * p0_0 + m01 * p0_1;
    let p1_1 = m10 * p0_0 + m11 * p0_1;
    let p2_0 = m00 * p1_0 + m01 * p1_1;
    let p2_1 = m10 * p1_0 + m11 * p1_1;
    let p3_0 = m00 * p2_0 + m01 * p2_1;
    let p3_1 = m10 * p2_0 + m11 * p2_1;

    let ira0 = da;
    let ira1 = ca0 * p0_0 + ca1 * p0_1;
    let ira2 = ca0 * p1_0 + ca1 * p1_1;
    let ira3 = ca0 * p2_0 + ca1 * p2_1;
    let o0_a = [
        ca0,
        ca0 * m00 + ca1 * m10,
        ca0 * m2_00 + ca1 * m2_10,
        ca0 * m3_00 + ca1 * m3_10,
    ];
    let o1_a = [
        ca1,
        ca0 * m01 + ca1 * m11,
        ca0 * m2_01 + ca1 * m2_11,
        ca0 * m3_01 + ca1 * m3_11,
    ];

    let irb0 = db;
    let irb1 = cb0 * p0_0 + cb1 * p0_1;
    let irb2 = cb0 * p1_0 + cb1 * p1_1;
    let irb3 = cb0 * p2_0 + cb1 * p2_1;
    let o0_b = [
        cb0,
        cb0 * m00 + cb1 * m10,
        cb0 * m2_00 + cb1 * m2_10,
        cb0 * m3_00 + cb1 * m3_10,
    ];
    let o1_b = [
        cb1,
        cb0 * m01 + cb1 * m11,
        cb0 * m2_01 + cb1 * m2_11,
        cb0 * m3_01 + cb1 * m3_11,
    ];

    let valid = m4_00.is_finite()
        && m4_01.is_finite()
        && m4_10.is_finite()
        && m4_11.is_finite()
        && p3_0.is_finite()
        && p3_1.is_finite()
        && ira3.is_finite()
        && irb3.is_finite()
        && o0_a[3].is_finite()
        && o1_a[3].is_finite()
        && o0_b[3].is_finite()
        && o1_b[3].is_finite();

    GedkBqLa4DualCoeffs {
        h0_a: [ira0, ira1, ira2, ira3],
        h1_a: [0.0_f64, ira0, ira1, ira2],
        h2_a: [0.0_f64, 0.0_f64, ira0, ira1],
        h3_a: [0.0_f64, 0.0_f64, 0.0_f64, ira0],
        o0_a,
        o1_a,
        h0_b: [irb0, irb1, irb2, irb3],
        h1_b: [0.0_f64, irb0, irb1, irb2],
        h2_b: [0.0_f64, 0.0_f64, irb0, irb1],
        h3_b: [0.0_f64, 0.0_f64, 0.0_f64, irb0],
        o0_b,
        o1_b,
        p3: [p3_0, p3_1],
        p2: [p2_0, p2_1],
        p1: [p1_0, p1_1],
        p0: [p0_0, p0_1],
        m4_c0: [m4_00, m4_10],
        m4_c1: [m4_01, m4_11],
        m00,
        m01,
        m10,
        m11,
        g0,
        g1,
        ca0,
        ca1,
        da,
        cb0,
        cb1,
        db,
        valid,
    }
}

/// Dual-output Lookahead-4 Block-State-Space 2-state linear IIR kernel (`FastMath`).
#[inline(never)]
fn gedk_biquad_ss_la4_2out_f64(
    c: &GedkBqLa4DualCoeffs,
    state: &mut [f64; 2],
    inp: &[f64],
    out_a: &mut [f64],
    out_b: &mut [f64],
) {
    let n = inp.len().min(out_a.len()).min(out_b.len());
    if n == 0 {
        return;
    }
    let mut s0 = state[0];
    let mut s1 = state[1];
    let mut idx = 0usize;
    if c.valid && n >= 4 {
        let vec_len = n & !3usize;
        let [p3_0, p3_1] = c.p3;
        let [p2_0, p2_1] = c.p2;
        let [p1_0, p1_1] = c.p1;
        let [p0_0, p0_1] = c.p0;
        let [m4_00, m4_10] = c.m4_c0;
        let [m4_01, m4_11] = c.m4_c1;
        let mut i = 0usize;
        while i < vec_len {
            let u0 = inp[i];
            let u1 = inp[i + 1];
            let u2 = inp[i + 2];
            let u3 = inp[i + 3];
            for k in 0..4 {
                let ya01 = c.h1_a[k] * u1 + c.h0_a[k] * u0;
                let ya23 = c.h3_a[k] * u3 + c.h2_a[k] * u2;
                out_a[i + k] = c.o1_a[k] * s1 + (c.o0_a[k] * s0 + (ya01 + ya23));
                let yb01 = c.h1_b[k] * u1 + c.h0_b[k] * u0;
                let yb23 = c.h3_b[k] * u3 + c.h2_b[k] * u2;
                out_b[i + k] = c.o1_b[k] * s1 + (c.o0_b[k] * s0 + (yb01 + yb23));
            }
            let f0 = (p2_0 * u1 + p3_0 * u0) + (p0_0 * u3 + p1_0 * u2);
            let f1 = (p2_1 * u1 + p3_1 * u0) + (p0_1 * u3 + p1_1 * u2);
            let ns0 = m4_01 * s1 + (m4_00 * s0 + f0);
            let ns1 = m4_11 * s1 + (m4_10 * s0 + f1);
            s0 = ns0;
            s1 = ns1;
            i += 4;
        }
        idx = vec_len;
    }
    for i in idx..n {
        let u = inp[i];
        out_a[i] = c.ca1 * s1 + (c.ca0 * s0 + c.da * u);
        out_b[i] = c.cb1 * s1 + (c.cb0 * s0 + c.db * u);
        let ns0 = c.m01 * s1 + (c.m00 * s0 + c.g0 * u);
        let ns1 = c.m11 * s1 + (c.m10 * s0 + c.g1 * u);
        s0 = ns0;
        s1 = ns1;
    }
    state[0] = s0;
    state[1] = s1;
}
"#;

/// Emits only the Lookahead-4 Block-State-Space BiQuad helper(s) actually referenced by generated
/// Rust code (ensuring zero dead-code warnings under `-D dead_code`).
pub fn emit_lookahead_bq_prelude(uses_single: bool, uses_dual: bool, out: &mut String) {
    if uses_single {
        out.push_str(LOOKAHEAD_BQ_HELPER_SRC);
        out.push('\n');
    }
    if uses_dual {
        out.push_str(LOOKAHEAD_BQ_2OUT_HELPER_SRC);
        out.push('\n');
    }
}

const FAITHFUL_TRIG_SMALL_F64_SRC: &str = r#"/// Portable FMA helper for faithful trig (`vfmadd` when `HW_FMA`, plain `a*b+c` otherwise).
#[inline(always)]
fn gedk_trig_fma_f64<const HW_FMA: bool>(a: f64, b: f64, c: f64) -> f64 {
    if HW_FMA { a.mul_add(b, c) } else { a * b + c }
}

/// Exact branchless rounding residual `a * b - p` where `p = a * b`.
#[inline(always)]
fn gedk_trig_two_prod_err_f64<const HW_FMA: bool>(a: f64, b: f64, p: f64) -> f64 {
    if HW_FMA {
        a.mul_add(b, -p)
    } else {
        const SPLIT: f64 = 134_217_729.0_f64; // 2^27 + 1
        let ca = a * SPLIT;
        let ah = ca - (ca - a);
        let al = a - ah;
        let cb = b * SPLIT;
        let bh = cb - (cb - b);
        let bl = b - bh;
        ((ah * bh - p) + ah * bl + al * bh) + al * bl
    }
}

/// Branchless, call-free faithful scalar `sin` core on `|r| <= pi/2`:
/// 2-stream even/odd Estrin minimax polynomial (degree 17 in `r`, `<= 1 ULP` for `|x| <= 1e9`),
/// paired with compensated `1 - r^2 / 8` split.
#[inline(always)]
fn gedk_sin_faithful_small_f64<const HW_FMA: bool>(r: f64, excess: f64) -> f64 {
    let sq = r * r;
    let sq2 = sq * sq;
    let mut even = -7.642670687724871e-13_f64;
    let mut odd = 2.7179201917912595e-15_f64;
    even = gedk_trig_fma_f64::<HW_FMA>(sq2, even, -2.5052106606880957e-8_f64);
    odd = gedk_trig_fma_f64::<HW_FMA>(sq2, odd, 1.6058926884092414e-10_f64);
    even = gedk_trig_fma_f64::<HW_FMA>(sq2, even, -0.00019841269841190684_f64);
    odd = gedk_trig_fma_f64::<HW_FMA>(sq2, odd, 2.7557319208102686e-6_f64);
    even = gedk_trig_fma_f64::<HW_FMA>(sq2, even, -0.04166666666666665_f64);
    odd = gedk_trig_fma_f64::<HW_FMA>(sq2, odd, 0.00833333333333314_f64);
    let curve = gedk_trig_fma_f64::<HW_FMA>(sq, odd, even);
    let eighth = r * -0.125_f64;
    let high = gedk_trig_fma_f64::<HW_FMA>(eighth, r, 1.0_f64);
    let rem8 = if HW_FMA {
        eighth.mul_add(r, 1.0_f64 - high)
    } else {
        let p8 = eighth * r;
        let e8 = gedk_trig_two_prod_err_f64::<false>(eighth, r, p8);
        ((1.0_f64 - high) + p8) + e8
    };
    let low = gedk_trig_fma_f64::<HW_FMA>(sq, curve, rem8);
    let minus_cos = gedk_trig_fma_f64::<HW_FMA>(sq, 0.41_f64, -1.0_f64);
    gedk_trig_fma_f64::<HW_FMA>(
        r,
        high,
        gedk_trig_fma_f64::<HW_FMA>(r, low, excess * minus_cos),
    )
}
"#;

const FAITHFUL_SIN_F64_SRC: &str = r#"/// Branchless, call-free faithful scalar `sin(x)` in `f64` (`<= 1 ULP` for `|x| <= 1e9`).
/// Uses 3-part Cody-Waite range reduction (`PI_HIGH + PI_MIDDLE + PI_LOW`) + 2-stream Estrin FMA.
#[inline(always)]
fn gedk_sin_faithful_f64<const HW_FMA: bool>(x: f64) -> f64 {
    let whole = 6755399441055744.0_f64;
    let shifted = gedk_trig_fma_f64::<HW_FMA>(x, 0.3183098861837907_f64, whole);
    let flip_bit = shifted.to_bits() << 63;
    let count = shifted - whole;
    let pi_hi = 3.141592653589793_f64;
    let pi_mid = 1.2246467991473532e-16_f64;
    let (rest, excess) = if HW_FMA {
        let rough = count.mul_add(-pi_hi, x);
        let rest = rough - count * pi_mid;
        let excess = count.mul_add(
            -2.9947698097183397e-33_f64,
            count.mul_add(pi_mid, rest - rough),
        );
        (rest, excess)
    } else {
        let p_hi = count * -pi_hi;
        let rough = x + p_hi;
        let e_hi = gedk_trig_two_prod_err_f64::<false>(count, -pi_hi, p_hi);
        let s_err = (x - rough) + p_hi;
        let corr = s_err + e_hi;
        let t1 = rough + corr;
        let v1 = t1 - rough;
        let e1 = (rough - (t1 - v1)) + (corr - v1);
        let c_mid = count * -pi_mid;
        let rest = t1 + c_mid;
        let v2 = rest - t1;
        let e2 = (t1 - (rest - v2)) + (c_mid - v2);
        let excess = count * -2.9947698097183397e-33_f64 - (e1 + e2);
        if count == 0.0_f64 { (x, 0.0_f64) } else { (rest, excess) }
    };
    let y = gedk_sin_faithful_small_f64::<HW_FMA>(rest, excess);
    f64::from_bits(y.to_bits() ^ flip_bit)
}
"#;

const FAITHFUL_COS_F64_SRC: &str = r#"/// Branchless, call-free faithful scalar `cos(x)` in `f64` (`<= 1 ULP` for `|x| <= 1e9`).
/// Uses phase-shifted 3-part Cody-Waite range reduction + 2-stream Estrin FMA.
#[inline(always)]
fn gedk_cos_faithful_f64<const HW_FMA: bool>(x: f64) -> f64 {
    let whole = 6755399441055744.0_f64;
    let shifted = gedk_trig_fma_f64::<HW_FMA>(x + 1.5707963267948966_f64, 0.3183098861837907_f64, whole);
    let flip_bit = shifted.to_bits() << 63;
    let count = (shifted - whole) - 0.5_f64;
    let pi_hi = 3.141592653589793_f64;
    let pi_mid = 1.2246467991473532e-16_f64;
    let (rest, excess) = if HW_FMA {
        let rough = count.mul_add(-pi_hi, x);
        let gained = count.mul_add(pi_hi, rough) - x;
        let rest = rough - count * pi_mid;
        let excess = count.mul_add(
            -2.9947698097183397e-33_f64,
            count.mul_add(pi_mid, rest - rough),
        );
        (rest, excess + gained)
    } else {
        let p_hi = count * -pi_hi;
        let rough = x + p_hi;
        let e_hi = gedk_trig_two_prod_err_f64::<false>(count, -pi_hi, p_hi);
        let s_err = (x - rough) + p_hi;
        let corr = s_err + e_hi;
        let t1 = rough + corr;
        let v1 = t1 - rough;
        let e1 = (rough - (t1 - v1)) + (corr - v1);
        let c_mid = count * -pi_mid;
        let rest = t1 + c_mid;
        let v2 = rest - t1;
        let e2 = (t1 - (rest - v2)) + (c_mid - v2);
        let excess = count * -2.9947698097183397e-33_f64 - (e1 + e2);
        (rest, excess)
    };
    let y = gedk_sin_faithful_small_f64::<HW_FMA>(rest, excess);
    f64::from_bits(y.to_bits() ^ flip_bit)
}
"#;

const FAITHFUL_TRIG_SMALL_F32_SRC: &str = r#"/// Portable FMA helper for faithful `f32` trig (`vfmadd` when `HW_FMA`, plain `a*b+c` otherwise).
#[inline(always)]
fn gedk_trig_fma_f32<const HW_FMA: bool>(a: f32, b: f32, c: f32) -> f32 {
    if HW_FMA { a.mul_add(b, c) } else { a * b + c }
}

/// Exact branchless rounding residual `a * b - p` in `f32`.
#[inline(always)]
fn gedk_trig_two_prod_err_f32<const HW_FMA: bool>(a: f32, b: f32, p: f32) -> f32 {
    if HW_FMA {
        a.mul_add(b, -p)
    } else {
        const SPLIT: f32 = 4097.0_f32; // 2^12 + 1
        let ca = a * SPLIT;
        let ah = ca - (ca - a);
        let al = a - ah;
        let cb = b * SPLIT;
        let bh = cb - (cb - b);
        let bl = b - bh;
        ((ah * bh - p) + ah * bl + al * bh) + al * bl
    }
}

/// Branchless, call-free faithful scalar `sin` core in `f32` (`<= 1 ULP` for `|x| <= 32768`).
#[inline(always)]
fn gedk_sin_faithful_small_f32<const HW_FMA: bool>(r: f32, excess: f32) -> f32 {
    let sq = r * r;
    let sq2 = sq * sq;
    let even = gedk_trig_fma_f32::<HW_FMA>(sq2, -0.0001980515_f32, -0.041666567_f32);
    let odd = gedk_trig_fma_f32::<HW_FMA>(sq2, 2.5966044e-6_f32, 0.008333_f32);
    let curve = gedk_trig_fma_f32::<HW_FMA>(sq, odd, even);
    let eighth = r * -0.125_f32;
    let high = gedk_trig_fma_f32::<HW_FMA>(eighth, r, 1.0_f32);
    let rem8 = if HW_FMA {
        eighth.mul_add(r, 1.0_f32 - high)
    } else {
        let p8 = eighth * r;
        let e8 = gedk_trig_two_prod_err_f32::<false>(eighth, r, p8);
        ((1.0_f32 - high) + p8) + e8
    };
    let low = gedk_trig_fma_f32::<HW_FMA>(sq, curve, rem8);
    let minus_cos = gedk_trig_fma_f32::<HW_FMA>(sq, 0.41_f32, -1.0_f32);
    gedk_trig_fma_f32::<HW_FMA>(
        r,
        high,
        gedk_trig_fma_f32::<HW_FMA>(r, low, excess * minus_cos),
    )
}
"#;

const FAITHFUL_SIN_F32_SRC: &str = r#"/// Branchless, call-free faithful scalar `sin(x)` in `f32` (`<= 1 ULP` for `|x| <= 32768`).
#[inline(always)]
fn gedk_sin_faithful_f32<const HW_FMA: bool>(x: f32) -> f32 {
    let whole = 12582912.0_f32;
    let shifted = gedk_trig_fma_f32::<HW_FMA>(x, 0.31830987_f32, whole);
    let flip_bit = shifted.to_bits() << 31;
    let count = shifted - whole;
    let pi_hi = 3.1415925_f32;
    let pi_mid = 1.509958e-7_f32;
    let (rest, excess) = if HW_FMA {
        let rough = count.mul_add(-pi_hi, x);
        let rest = rough - count * pi_mid;
        let excess = count.mul_add(
            -3.430249e-15_f32,
            count.mul_add(pi_mid, rest - rough),
        );
        (rest, excess)
    } else {
        let p_hi = count * -pi_hi;
        let rough = x + p_hi;
        let e_hi = gedk_trig_two_prod_err_f32::<false>(count, -pi_hi, p_hi);
        let s_err = (x - rough) + p_hi;
        let corr = s_err + e_hi;
        let t1 = rough + corr;
        let v1 = t1 - rough;
        let e1 = (rough - (t1 - v1)) + (corr - v1);
        let c_mid = count * -pi_mid;
        let rest = t1 + c_mid;
        let v2 = rest - t1;
        let e2 = (t1 - (rest - v2)) + (c_mid - v2);
        let excess = count * -3.430249e-15_f32 - (e1 + e2);
        if count == 0.0_f32 { (x, 0.0_f32) } else { (rest, excess) }
    };
    let y = gedk_sin_faithful_small_f32::<HW_FMA>(rest, excess);
    f32::from_bits(y.to_bits() ^ flip_bit)
}
"#;

const FAITHFUL_COS_F32_SRC: &str = r#"/// Branchless, call-free faithful scalar `cos(x)` in `f32` (`<= 1 ULP` for `|x| <= 32768`).
#[inline(always)]
fn gedk_cos_faithful_f32<const HW_FMA: bool>(x: f32) -> f32 {
    let whole = 12582912.0_f32;
    let shifted = gedk_trig_fma_f32::<HW_FMA>(x + 1.5707964_f32, 0.31830987_f32, whole);
    let flip_bit = shifted.to_bits() << 31;
    let count = (shifted - whole) - 0.5_f32;
    let pi_hi = 3.1415925_f32;
    let pi_mid = 1.509958e-7_f32;
    let (rest, excess) = if HW_FMA {
        let rough = count.mul_add(-pi_hi, x);
        let gained = count.mul_add(pi_hi, rough) - x;
        let rest = rough - count * pi_mid;
        let excess = count.mul_add(
            -3.430249e-15_f32,
            count.mul_add(pi_mid, rest - rough),
        );
        (rest, excess + gained)
    } else {
        let p_hi = count * -pi_hi;
        let rough = x + p_hi;
        let e_hi = gedk_trig_two_prod_err_f32::<false>(count, -pi_hi, p_hi);
        let s_err = (x - rough) + p_hi;
        let corr = s_err + e_hi;
        let t1 = rough + corr;
        let v1 = t1 - rough;
        let e1 = (rough - (t1 - v1)) + (corr - v1);
        let c_mid = count * -pi_mid;
        let rest = t1 + c_mid;
        let v2 = rest - t1;
        let e2 = (t1 - (rest - v2)) + (c_mid - v2);
        let excess = count * -3.430249e-15_f32 - (e1 + e2);
        (rest, excess)
    };
    let y = gedk_sin_faithful_small_f32::<HW_FMA>(rest, excess);
    f32::from_bits(y.to_bits() ^ flip_bit)
}
"#;

/// Emits only the faithful trig helper functions actually referenced by generated Rust code
/// (ensuring zero dead-code warnings).
pub fn emit_faithful_trig_prelude(
    uses_sin_f64: bool,
    uses_cos_f64: bool,
    uses_sin_f32: bool,
    uses_cos_f32: bool,
    out: &mut String,
) {
    if uses_sin_f64 || uses_cos_f64 {
        out.push_str(FAITHFUL_TRIG_SMALL_F64_SRC);
        out.push('\n');
    }
    if uses_sin_f64 {
        out.push_str(FAITHFUL_SIN_F64_SRC);
        out.push('\n');
    }
    if uses_cos_f64 {
        out.push_str(FAITHFUL_COS_F64_SRC);
        out.push('\n');
    }
    if uses_sin_f32 || uses_cos_f32 {
        out.push_str(FAITHFUL_TRIG_SMALL_F32_SRC);
        out.push('\n');
    }
    if uses_sin_f32 {
        out.push_str(FAITHFUL_SIN_F32_SRC);
        out.push('\n');
    }
    if uses_cos_f32 {
        out.push_str(FAITHFUL_COS_F32_SRC);
        out.push('\n');
    }
}

/// Portable FMA helper for faithful trig (`vfmadd` when `HW_FMA`, plain `a*b+c` otherwise).
#[inline(always)]
fn gedk_trig_fma_f64<const HW_FMA: bool>(a: f64, b: f64, c: f64) -> f64 {
    if HW_FMA { a.mul_add(b, c) } else { a * b + c }
}

/// Exact branchless rounding residual `a * b - p` where `p = a * b`.
#[inline(always)]
fn gedk_trig_two_prod_err_f64<const HW_FMA: bool>(a: f64, b: f64, p: f64) -> f64 {
    if HW_FMA {
        a.mul_add(b, -p)
    } else {
        const SPLIT: f64 = 134_217_729.0_f64; // 2^27 + 1
        let ca = a * SPLIT;
        let ah = ca - (ca - a);
        let al = a - ah;
        let cb = b * SPLIT;
        let bh = cb - (cb - b);
        let bl = b - bh;
        ((ah * bh - p) + ah * bl + al * bh) + al * bl
    }
}

/// Branchless, call-free faithful scalar `sin` core on `|r| <= pi/2` (`f64`).
#[inline(always)]
fn gedk_sin_faithful_small_f64<const HW_FMA: bool>(r: f64, excess: f64) -> f64 {
    let sq = r * r;
    let sq2 = sq * sq;
    let mut even = -7.642670687724871e-13_f64;
    let mut odd = 2.7179201917912595e-15_f64;
    even = gedk_trig_fma_f64::<HW_FMA>(sq2, even, -2.5052106606880957e-8_f64);
    odd = gedk_trig_fma_f64::<HW_FMA>(sq2, odd, 1.6058926884092414e-10_f64);
    even = gedk_trig_fma_f64::<HW_FMA>(sq2, even, -0.00019841269841190684_f64);
    odd = gedk_trig_fma_f64::<HW_FMA>(sq2, odd, 2.7557319208102686e-6_f64);
    even = gedk_trig_fma_f64::<HW_FMA>(sq2, even, -0.04166666666666665_f64);
    odd = gedk_trig_fma_f64::<HW_FMA>(sq2, odd, 0.00833333333333314_f64);
    let curve = gedk_trig_fma_f64::<HW_FMA>(sq, odd, even);
    let eighth = r * -0.125_f64;
    let high = gedk_trig_fma_f64::<HW_FMA>(eighth, r, 1.0_f64);
    let rem8 = if HW_FMA {
        eighth.mul_add(r, 1.0_f64 - high)
    } else {
        let p8 = eighth * r;
        let e8 = gedk_trig_two_prod_err_f64::<false>(eighth, r, p8);
        ((1.0_f64 - high) + p8) + e8
    };
    let low = gedk_trig_fma_f64::<HW_FMA>(sq, curve, rem8);
    let minus_cos = gedk_trig_fma_f64::<HW_FMA>(sq, 0.41_f64, -1.0_f64);
    gedk_trig_fma_f64::<HW_FMA>(
        r,
        high,
        gedk_trig_fma_f64::<HW_FMA>(r, low, excess * minus_cos),
    )
}

/// Branchless, call-free faithful scalar `sin(x)` in `f64` (`<= 1 ULP` for `|x| <= 1e9`).
#[inline(always)]
#[allow(clippy::approx_constant)]
pub fn gedk_sin_faithful_f64<const HW_FMA: bool>(x: f64) -> f64 {
    let whole = 6755399441055744.0_f64;
    let shifted = gedk_trig_fma_f64::<HW_FMA>(x, 0.3183098861837907_f64, whole);
    let flip_bit = shifted.to_bits() << 63;
    let count = shifted - whole;
    let pi_hi = 3.141592653589793_f64;
    let pi_mid = 1.2246467991473532e-16_f64;
    let (rest, excess) = if HW_FMA {
        let rough = count.mul_add(-pi_hi, x);
        let rest = rough - count * pi_mid;
        let excess = count.mul_add(
            -2.9947698097183397e-33_f64,
            count.mul_add(pi_mid, rest - rough),
        );
        (rest, excess)
    } else {
        let p_hi = count * -pi_hi;
        let rough = x + p_hi;
        let e_hi = gedk_trig_two_prod_err_f64::<false>(count, -pi_hi, p_hi);
        let s_err = (x - rough) + p_hi;
        let corr = s_err + e_hi;
        let t1 = rough + corr;
        let v1 = t1 - rough;
        let e1 = (rough - (t1 - v1)) + (corr - v1);
        let c_mid = count * -pi_mid;
        let rest = t1 + c_mid;
        let v2 = rest - t1;
        let e2 = (t1 - (rest - v2)) + (c_mid - v2);
        let excess = count * -2.9947698097183397e-33_f64 - (e1 + e2);
        if count == 0.0_f64 { (x, 0.0_f64) } else { (rest, excess) }
    };
    let y = gedk_sin_faithful_small_f64::<HW_FMA>(rest, excess);
    f64::from_bits(y.to_bits() ^ flip_bit)
}

/// Branchless, call-free faithful scalar `cos(x)` in `f64` (`<= 1 ULP` for `|x| <= 1e9`).
#[inline(always)]
#[allow(clippy::approx_constant)]
pub fn gedk_cos_faithful_f64<const HW_FMA: bool>(x: f64) -> f64 {
    let whole = 6755399441055744.0_f64;
    let shifted =
        gedk_trig_fma_f64::<HW_FMA>(x + 1.5707963267948966_f64, 0.3183098861837907_f64, whole);
    let flip_bit = shifted.to_bits() << 63;
    let count = (shifted - whole) - 0.5_f64;
    let pi_hi = 3.141592653589793_f64;
    let pi_mid = 1.2246467991473532e-16_f64;
    let (rest, excess) = if HW_FMA {
        let rough = count.mul_add(-pi_hi, x);
        let gained = count.mul_add(pi_hi, rough) - x;
        let rest = rough - count * pi_mid;
        let excess = count.mul_add(
            -2.9947698097183397e-33_f64,
            count.mul_add(pi_mid, rest - rough),
        );
        (rest, excess + gained)
    } else {
        let p_hi = count * -pi_hi;
        let rough = x + p_hi;
        let e_hi = gedk_trig_two_prod_err_f64::<false>(count, -pi_hi, p_hi);
        let s_err = (x - rough) + p_hi;
        let corr = s_err + e_hi;
        let t1 = rough + corr;
        let v1 = t1 - rough;
        let e1 = (rough - (t1 - v1)) + (corr - v1);
        let c_mid = count * -pi_mid;
        let rest = t1 + c_mid;
        let v2 = rest - t1;
        let e2 = (t1 - (rest - v2)) + (c_mid - v2);
        let excess = count * -2.9947698097183397e-33_f64 - (e1 + e2);
        (rest, excess)
    };
    let y = gedk_sin_faithful_small_f64::<HW_FMA>(rest, excess);
    f64::from_bits(y.to_bits() ^ flip_bit)
}

/// Portable FMA helper for faithful `f32` trig (`vfmadd` when `HW_FMA`, plain `a*b+c` otherwise).
#[inline(always)]
fn gedk_trig_fma_f32<const HW_FMA: bool>(a: f32, b: f32, c: f32) -> f32 {
    if HW_FMA { a.mul_add(b, c) } else { a * b + c }
}

/// Exact branchless rounding residual `a * b - p` in `f32`.
#[inline(always)]
fn gedk_trig_two_prod_err_f32<const HW_FMA: bool>(a: f32, b: f32, p: f32) -> f32 {
    if HW_FMA {
        a.mul_add(b, -p)
    } else {
        const SPLIT: f32 = 4097.0_f32; // 2^12 + 1
        let ca = a * SPLIT;
        let ah = ca - (ca - a);
        let al = a - ah;
        let cb = b * SPLIT;
        let bh = cb - (cb - b);
        let bl = b - bh;
        ((ah * bh - p) + ah * bl + al * bh) + al * bl
    }
}

/// Branchless, call-free faithful scalar `sin` core on `|r| <= pi/2` (`f32`).
#[inline(always)]
fn gedk_sin_faithful_small_f32<const HW_FMA: bool>(r: f32, excess: f32) -> f32 {
    let sq = r * r;
    let sq2 = sq * sq;
    let even = gedk_trig_fma_f32::<HW_FMA>(sq2, -0.0001980515_f32, -0.041666567_f32);
    let odd = gedk_trig_fma_f32::<HW_FMA>(sq2, 2.5966044e-6_f32, 0.008333_f32);
    let curve = gedk_trig_fma_f32::<HW_FMA>(sq, odd, even);
    let eighth = r * -0.125_f32;
    let high = gedk_trig_fma_f32::<HW_FMA>(eighth, r, 1.0_f32);
    let rem8 = if HW_FMA {
        eighth.mul_add(r, 1.0_f32 - high)
    } else {
        let p8 = eighth * r;
        let e8 = gedk_trig_two_prod_err_f32::<false>(eighth, r, p8);
        ((1.0_f32 - high) + p8) + e8
    };
    let low = gedk_trig_fma_f32::<HW_FMA>(sq, curve, rem8);
    let minus_cos = gedk_trig_fma_f32::<HW_FMA>(sq, 0.41_f32, -1.0_f32);
    gedk_trig_fma_f32::<HW_FMA>(
        r,
        high,
        gedk_trig_fma_f32::<HW_FMA>(r, low, excess * minus_cos),
    )
}

/// Branchless, call-free faithful scalar `sin(x)` in `f32` (`<= 1 ULP` for `|x| <= 32768`).
#[inline(always)]
#[allow(clippy::approx_constant)]
pub fn gedk_sin_faithful_f32<const HW_FMA: bool>(x: f32) -> f32 {
    let whole = 12582912.0_f32;
    let shifted = gedk_trig_fma_f32::<HW_FMA>(x, 0.31830987_f32, whole);
    let flip_bit = shifted.to_bits() << 31;
    let count = shifted - whole;
    let pi_hi = 3.1415925_f32;
    let pi_mid = 1.509958e-7_f32;
    let (rest, excess) = if HW_FMA {
        let rough = count.mul_add(-pi_hi, x);
        let rest = rough - count * pi_mid;
        let excess = count.mul_add(
            -3.430249e-15_f32,
            count.mul_add(pi_mid, rest - rough),
        );
        (rest, excess)
    } else {
        let p_hi = count * -pi_hi;
        let rough = x + p_hi;
        let e_hi = gedk_trig_two_prod_err_f32::<false>(count, -pi_hi, p_hi);
        let s_err = (x - rough) + p_hi;
        let corr = s_err + e_hi;
        let t1 = rough + corr;
        let v1 = t1 - rough;
        let e1 = (rough - (t1 - v1)) + (corr - v1);
        let c_mid = count * -pi_mid;
        let rest = t1 + c_mid;
        let v2 = rest - t1;
        let e2 = (t1 - (rest - v2)) + (c_mid - v2);
        let excess = count * -3.430249e-15_f32 - (e1 + e2);
        if count == 0.0_f32 { (x, 0.0_f32) } else { (rest, excess) }
    };
    let y = gedk_sin_faithful_small_f32::<HW_FMA>(rest, excess);
    f32::from_bits(y.to_bits() ^ flip_bit)
}

/// Branchless, call-free faithful scalar `cos(x)` in `f32` (`<= 1 ULP` for `|x| <= 32768`).
#[inline(always)]
#[allow(clippy::approx_constant)]
pub fn gedk_cos_faithful_f32<const HW_FMA: bool>(x: f32) -> f32 {
    let whole = 12582912.0_f32;
    let shifted = gedk_trig_fma_f32::<HW_FMA>(x + 1.5707964_f32, 0.31830987_f32, whole);
    let flip_bit = shifted.to_bits() << 31;
    let count = (shifted - whole) - 0.5_f32;
    let pi_hi = 3.1415925_f32;
    let pi_mid = 1.509958e-7_f32;
    let (rest, excess) = if HW_FMA {
        let rough = count.mul_add(-pi_hi, x);
        let gained = count.mul_add(pi_hi, rough) - x;
        let rest = rough - count * pi_mid;
        let excess = count.mul_add(
            -3.430249e-15_f32,
            count.mul_add(pi_mid, rest - rough),
        );
        (rest, excess + gained)
    } else {
        let p_hi = count * -pi_hi;
        let rough = x + p_hi;
        let e_hi = gedk_trig_two_prod_err_f32::<false>(count, -pi_hi, p_hi);
        let s_err = (x - rough) + p_hi;
        let corr = s_err + e_hi;
        let t1 = rough + corr;
        let v1 = t1 - rough;
        let e1 = (rough - (t1 - v1)) + (corr - v1);
        let c_mid = count * -pi_mid;
        let rest = t1 + c_mid;
        let v2 = rest - t1;
        let e2 = (t1 - (rest - v2)) + (c_mid - v2);
        let excess = count * -3.430249e-15_f32 - (e1 + e2);
        (rest, excess)
    };
    let y = gedk_sin_faithful_small_f32::<HW_FMA>(rest, excess);
    f32::from_bits(y.to_bits() ^ flip_bit)
}

/// Maps each `(RecGroupId, lane)` or `Delay` node to either its SoA array slot or scalar field.
struct StateLayout {
    /// `(RecGroupId, lane) -> (soa_group_idx, slot_idx, lane_idx)`
    rec_soa: HashMap<(RecGroupId, usize), (usize, usize, usize)>,
    /// `delay_node_id -> (soa_group_idx, delay_slot_idx, lane_idx)`
    delay_soa: HashMap<SigId, (usize, usize, usize)>,
    /// `delay_node_id -> &DelayPlan`
    delay_plans: HashMap<SigId, DelayPlan>,
    /// `rdtable_node_id -> elide_saturation`
    table_node_elide: HashMap<SigId, bool>,
    /// `tap_idx -> elide_bounds_check`
    tap_elide: Vec<bool>,
    /// `SigId` cached as `self.c_{id}` (Init / Block rate nodes)
    cached_nodes: HashSet<SigId>,
    /// `SigId -> scratch_idx` (for chunked `process_block`)
    scratch_index: HashMap<SigId, usize>,
    /// `GlobalId -> meter_index` in `panel.meters`
    meter_index_by_global: HashMap<usize, usize>,
    /// `BufferId -> display_index` in `panel.displays`
    display_index_by_buffer: HashMap<usize, usize>,
    /// Surviving functional MIDI usage.
    midi_usage: MidiUsage,
    /// `(frames, channels)` for each `AudioAssetDef` in `program.audio_assets`.
    audio_asset_dims: Vec<(usize, usize)>,
    /// True when compiled in opt-in `FunctionalOptMode::FastMath` mode.
    fast_math: bool,
    /// Single-use FMA plans (`FastMath` mode only; empty otherwise).
    fma_plans: HashMap<SigId, FmaPlan>,
    /// Single-use `Mul` nodes fused into `fma_plans` (`FastMath` mode only; empty otherwise).
    fma_consumed_muls: HashSet<SigId>,
    /// Nodes proven non-NaN and strictly nonzero (`min > 0` or `max < 0`) under raw `set_param`.
    proven_nonzero: HashSet<SigId>,
    /// Nodes proven non-NaN and strictly positive (`min > 0`) under raw `set_param`.
    proven_positive: HashSet<SigId>,
    /// Nodes proven non-NaN and non-negative (`min >= 0`) under raw `set_param`.
    proven_nonneg: HashSet<SigId>,
    /// Shared SoA ring-buffer ownership: `(g_idx, d_idx) -> (owner_d_idx, cap, mask)` when
    /// multiple `RingBuffer` delays in the same SoA group delay the exact same lane inputs.
    soa_delay_ring_owner: HashMap<(usize, usize), (usize, usize, usize)>,
    /// Non-SoA `RingBuffer` delays stored inline as `[f64; cap + 2]` inside `Dsp` (for `cap <= 512`
    /// and aggregate inline budget `<= 4096` slots = 32 KiB) to eliminate heap indirection,
    /// runtime length checks, GP register spills, and 4K-page aliasing between rings.
    inline_rings: HashSet<SigId>,
}

impl StateLayout {
    fn build(program: &Program, compiled: &CompiledGraph, panel: &DspProbes) -> Self {
        let mut rec_soa = HashMap::new();
        let mut delay_soa = HashMap::new();
        let mut scratch_index = HashMap::new();
        let delay_plans: HashMap<SigId, DelayPlan> = compiled
            .delay_plans
            .iter()
            .map(|dp| (dp.node, dp.clone()))
            .collect();

        let mut soa_delay_ring_owner: HashMap<(usize, usize), (usize, usize, usize)> =
            HashMap::new();

        if let Some(cs) = &compiled.chunk_schedule {
            for (g_idx, grp) in cs.soa_groups.iter().enumerate() {
                for (slot_idx, slot) in grp.lane_rec_states.iter().enumerate() {
                    for (lane_idx, &key) in slot.iter().enumerate() {
                        rec_soa.insert(key, (g_idx, slot_idx, lane_idx));
                    }
                }
                let mut input_owner: HashMap<Vec<SigId>, (usize, usize)> = HashMap::new();
                let mut ring_slots: Vec<(usize, Vec<SigId>)> = Vec::new();
                for (d_idx, d_nodes) in grp.lane_delays.iter().enumerate() {
                    for (lane_idx, &sid) in d_nodes.iter().enumerate() {
                        delay_soa.insert(sid, (g_idx, d_idx, lane_idx));
                    }
                    if let DelayStorage::RingBuffer { cap, .. } = delay_plans[&d_nodes[0]].storage {
                        let inputs_key: Vec<SigId> = d_nodes
                            .iter()
                            .map(|&sid| match compiled.graph.node(sid) {
                                SigNode::Delay { input, .. } => *input,
                                _ => unreachable!(),
                            })
                            .collect();
                        input_owner
                            .entry(inputs_key.clone())
                            .and_modify(|(_, max_cap)| {
                                if cap > *max_cap {
                                    *max_cap = cap;
                                }
                            })
                            .or_insert((d_idx, cap));
                        ring_slots.push((d_idx, inputs_key));
                    }
                }
                for (d_idx, inputs_key) in ring_slots {
                    let (owner_d, max_cap) = input_owner[&inputs_key];
                    soa_delay_ring_owner.insert((g_idx, d_idx), (owner_d, max_cap, max_cap - 1));
                }
            }
            for (i, &sid) in cs.scratch_nodes.iter().enumerate() {
                scratch_index.insert(sid, i);
            }
        }

        let mut proven_nonzero = HashSet::new();
        let mut proven_positive = HashSet::new();
        let mut proven_nonneg = HashSet::new();
        let hard_fx = super::interval_fixpoint::analyze_fixpoint(&compiled.graph, program, true);
        if hard_fx.verified_post_fixpoint {
            for (i, iv) in hard_fx.intervals.iter().enumerate() {
                if iv.is_bottom || iv.may_be_nan {
                    continue;
                }
                let sid = SigId(i);
                if iv.min > 0.0 || iv.max < 0.0 {
                    proven_nonzero.insert(sid);
                }
                if iv.min > 0.0 {
                    proven_positive.insert(sid);
                }
                if iv.min >= 0.0 {
                    proven_nonneg.insert(sid);
                }
            }
        }

        let mut table_node_elide = HashMap::new();
        for tp in &compiled.table_plans {
            for &(sid, elide) in &tp.node_elide_saturation {
                table_node_elide.insert(sid, elide);
            }
        }

        let tap_elide = compiled
            .tap_plans
            .iter()
            .map(|tp| tp.elide_bounds_check)
            .collect();

        let mut cached_nodes = HashSet::new();
        for &id in compiled
            .init_order
            .iter()
            .chain(&compiled.slider_only_order)
            .chain(&compiled.transport_only_order)
            .chain(&compiled.slider_and_transport_order)
        {
            cached_nodes.insert(id);
        }

        let meter_index_by_global = panel
            .meters
            .iter()
            .map(|m| (m.global_id, m.index))
            .collect();
        let display_index_by_buffer = panel
            .displays
            .iter()
            .map(|d| (d.buffer_id, d.index))
            .collect();

        let mut inline_rings: HashSet<SigId> = HashSet::new();
        let mut ring_cands: Vec<(usize, SigId)> = compiled
            .delay_plans
            .iter()
            .filter_map(|dp| {
                if delay_soa.contains_key(&dp.node) {
                    return None;
                }
                if let DelayStorage::RingBuffer { cap, .. } = dp.storage
                    && cap <= 512
                {
                    return Some((cap, dp.node));
                }
                None
            })
            .collect();
        ring_cands.sort_unstable_by_key(|&(cap, sid)| (cap, sid.0));
        let mut inline_ring_slots = 0usize;
        for (cap, sid) in ring_cands {
            if inline_ring_slots + cap <= 4096 {
                inline_ring_slots += cap;
                inline_rings.insert(sid);
            }
        }

        Self {
            rec_soa,
            delay_soa,
            delay_plans,
            table_node_elide,
            tap_elide,
            cached_nodes,
            scratch_index,
            meter_index_by_global,
            display_index_by_buffer,
            midi_usage: compiled.midi_usage.clone(),
            audio_asset_dims: program
                .audio_assets
                .iter()
                .map(|a| (a.frames, a.channels))
                .collect(),
            fast_math: compiled.fast_math,
            fma_plans: compiled.fma_plans.clone(),
            fma_consumed_muls: compiled.fma_consumed_muls.clone(),
            proven_nonzero,
            proven_positive,
            proven_nonneg,
            soa_delay_ring_owner,
            inline_rings,
        }
    }

    fn soa_ring_storage(&self, g_idx: usize, d_idx: usize) -> Option<(usize, usize, usize)> {
        self.soa_delay_ring_owner.get(&(g_idx, d_idx)).copied()
    }

    fn rec_field(&self, group: RecGroupId, lane: usize) -> String {
        if let Some(&(g, s, l)) = self.rec_soa.get(&(group, lane)) {
            format!("self.rec_soa_{g}_{s}[{l}]")
        } else {
            format!("self.rec_{}_{lane}", group.0)
        }
    }
}

pub struct EmitRustContext<'a> {
    pub program: &'a Program,
    pub entry: &'a str,
    pub compiled: &'a CompiledGraph,
    pub params: &'a [NativeParamMeta],
    pub panel: &'a DspProbes,
    pub num_inputs: usize,
    pub num_outputs: usize,
    pub compiled_dsp_trait: Option<&'a str>,
}

/// Emits complete pure-Rust `pub struct Dsp` source for a compiled functional DSP graph.
pub fn emit(ctx: &EmitRustContext<'_>) -> String {
    let layout = StateLayout::build(ctx.program, ctx.compiled, ctx.panel);
    let graph = &ctx.compiled.graph;
    let mut out = String::with_capacity(16384);

    let _ = writeln!(
        out,
        "{RUST_DSP_HEADER_MARKER} {VERSION} from {} (functional DSP). Edit the TypeScript source, not this file.",
        ctx.entry
    );
    out.push_str("#![allow(warnings)]\n\n");
    out.push_str(MIDI_RUNTIME_SRC);
    out.push('\n');
    out.push_str(NUMERIC_HELPERS_SRC);
    out.push('\n');
    out.push_str(FUNCTIONAL_HELPERS_SRC);
    out.push('\n');
    let has_fft = graph
        .taps
        .iter()
        .any(|t| matches!(t.kind, TapKind::DisplayFftMagnitude { .. }));
    if has_fft {
        out.push_str(FUNCTIONAL_FFT_SRC);
        out.push('\n');
    }
    let uses_lookahead_1p = ctx.compiled.lookahead_1p.is_some()
        || ctx.compiled.chunk_schedule.as_ref().is_some_and(|cs| {
            cs.stages
                .iter()
                .any(|st| matches!(st, LoopStage::Lookahead1p { .. }))
        });
    if uses_lookahead_1p {
        out.push_str(LOOKAHEAD_1P_HELPER_SRC);
        out.push('\n');
    }
    if ctx.program.functional_midi.is_some() {
        out.push_str(super::midi_codegen::RUST_USE_MIDI_PRELUDE_SRC);
        out.push('\n');
    }

    let mut body = String::with_capacity(12288);
    emit_embedded_audio_assets(ctx.program, graph, &mut body);

    emit_struct_def(ctx, &layout, &mut body);
    body.push_str("impl Default for Dsp {\n    fn default() -> Self { Self::new() }\n}\n\n");
    body.push_str("impl Dsp {\n");
    emit_constants_and_lifecycle(ctx, &layout, &mut body);
    emit_midi_helpers(ctx, &mut body);
    emit_rate_helpers(ctx, &layout, &mut body);
    emit_process_sample(ctx, &layout, &mut body);
    let mut extra_fns = String::new();
    emit_process_block(ctx, &layout, &mut body, &mut extra_fns);
    emit_panel_and_misc(ctx, &mut body);
    body.push_str("}\n");
    if !extra_fns.is_empty() {
        body.push('\n');
        body.push_str(&extra_fns);
    }
    crate::native_dsp::emit_compiled_dsp_trait_impl(ctx.compiled_dsp_trait, &mut body);

    let uses_sin_f64 = body.contains("gedk_sin_faithful_f64::<");
    let uses_cos_f64 = body.contains("gedk_cos_faithful_f64::<");
    let uses_sin_f32 = body.contains("gedk_sin_faithful_f32::<");
    let uses_cos_f32 = body.contains("gedk_cos_faithful_f32::<");
    emit_faithful_trig_prelude(
        uses_sin_f64,
        uses_cos_f64,
        uses_sin_f32,
        uses_cos_f32,
        &mut out,
    );
    let math_flags = FaithfulMathFlags {
        fma: body.contains("gedk_fma::<"),
        exp: body.contains("gedk_exp_faithful_f64::<"),
        ln: body.contains("gedk_ln_faithful_f64::<"),
        ln_pos: body.contains("gedk_ln_faithful_pos_f64::<"),
        log10: body.contains("gedk_log10_faithful_f64::<"),
        log10_pos: body.contains("gedk_log10_faithful_pos_f64::<"),
        log2: body.contains("gedk_log2_faithful_f64::<"),
        log2_pos: body.contains("gedk_log2_faithful_pos_f64::<"),
        tan: body.contains("gedk_tan_faithful_f64::<"),
    };
    emit_faithful_math_prelude(math_flags, &mut out);
    let uses_lbq_single = body.contains("gedk_biquad_ss_la4_f64(");
    let uses_lbq_dual = body.contains("gedk_biquad_ss_la4_2out_f64(");
    emit_lookahead_bq_prelude(uses_lbq_single, uses_lbq_dual, &mut out);
    out.push_str(&body);

    let _ = graph;
    out
}

fn emit_embedded_audio_assets(program: &Program, graph: &SignalGraph, out: &mut String) {
    let mut used_assets: Vec<usize> = graph
        .nodes
        .iter()
        .filter_map(|n| match n {
            SigNode::AudioTable { asset, .. } => Some(*asset),
            _ => None,
        })
        .collect();
    used_assets.sort_unstable();
    used_assets.dedup();
    for aid in used_assets {
        let Some(def) = program.audio_assets.get(aid) else {
            continue;
        };
        let _ = writeln!(out, "static GEDK_ASSET_{aid}: &[u8] = b\"\\");
        let mut col = 0usize;
        for &sample in &def.samples {
            for b in sample.to_le_bytes() {
                let _ = write!(out, "\\x{b:02x}");
                col += 1;
                if col == 16 {
                    out.push_str("\\\n");
                    col = 0;
                }
            }
        }
        out.push_str("\";\n\n");
    }
}

fn emit_struct_def(ctx: &EmitRustContext<'_>, layout: &StateLayout, out: &mut String) {
    let compiled = ctx.compiled;
    let graph = &compiled.graph;

    out.push_str("pub struct Dsp {\n");
    let _ = writeln!(out, "    sliders: [f64; {}],", ctx.params.len());
    out.push_str("    slider_dirty: bool,\n");
    out.push_str("    transport_dirty: bool,\n");
    out.push_str("    has_initialized: bool,\n");
    out.push_str("    rng_state: u64,\n");
    out.push_str("    srate: f64,\n");
    out.push_str("    num_ch: f64,\n");
    out.push_str("    samplesblock: f64,\n");
    out.push_str("    host_block_size: Option<usize>,\n");
    out.push_str("    tempo: f64,\n");
    out.push_str("    play_state: f64,\n");
    out.push_str("    play_position: f64,\n");
    out.push_str("    beat_position: f64,\n");
    out.push_str("    ts_num: f64,\n");
    out.push_str("    ts_denom: f64,\n");
    out.push_str("    pdc_delay: f64,\n");
    out.push_str("    ext_noinit: f64,\n");
    out.push_str("    ext_tail_size: f64,\n");
    out.push_str("    ext_gr_meter: f64,\n");
    out.push_str("    midi_in: GedkMidiList,\n");
    out.push_str("    midi_in_pos: usize,\n");
    out.push_str("    midi_in_fresh: bool,\n");
    out.push_str("    midi_out: GedkMidiList,\n");

    // Panel meters & display buffers.
    let _ = writeln!(out, "    meters: [f64; {}],", ctx.panel.meters.len());
    for d in &ctx.panel.displays {
        let _ = writeln!(out, "    disp_{}: Vec<f64>,", d.index);
        let _ = writeln!(out, "    disp_{}_pos: usize,", d.index);
    }
    for (t_idx, tap) in graph.taps.iter().enumerate() {
        if matches!(tap.kind, TapKind::DisplayFftMagnitude { .. }) {
            let _ = writeln!(out, "    fft_{t_idx}_ring: Vec<f64>,");
            let _ = writeln!(out, "    fft_{t_idx}_win: Vec<f64>,");
            let _ = writeln!(out, "    fft_{t_idx}_re: Vec<f64>,");
            let _ = writeln!(out, "    fft_{t_idx}_im: Vec<f64>,");
            let _ = writeln!(out, "    fft_{t_idx}_smooth: Vec<f64>,");
            let _ = writeln!(out, "    fft_{t_idx}_wpos: usize,");
            let _ = writeln!(out, "    fft_{t_idx}_cnt: usize,");
            let _ = writeln!(out, "    fft_{t_idx}_seeded: bool,");
        }
    }

    // Hoisted Init / Block scalars.
    let mut cached_sorted: Vec<SigId> = layout.cached_nodes.iter().copied().collect();
    cached_sorted.sort_unstable();
    for id in &cached_sorted {
        let _ = writeln!(out, "    c_{}: f64,", id.0);
    }

    // RdTables.
    for tp in &compiled.table_plans {
        let _ = writeln!(out, "    tbl_{}: Vec<f64>,", tp.table);
    }

    // SoA packed recursive & delay state.
    if let Some(cs) = &compiled.chunk_schedule {
        for (g_idx, grp) in cs.soa_groups.iter().enumerate() {
            let k = grp.width;
            for slot_idx in 0..grp.lane_rec_states.len() {
                let _ = writeln!(out, "    rec_soa_{g_idx}_{slot_idx}: [f64; {k}],");
            }
            for (d_idx, d_nodes) in grp.lane_delays.iter().enumerate() {
                let dp = &layout.delay_plans[&d_nodes[0]];
                match dp.storage {
                    DelayStorage::Zero => {}
                    DelayStorage::Scalar1 => {
                        let _ = writeln!(out, "    del_soa_{g_idx}_{d_idx}: [f64; {k}],");
                    }
                    DelayStorage::Scalar2 => {
                        let _ = writeln!(out, "    del_soa_{g_idx}_{d_idx}_0: [f64; {k}],");
                        let _ = writeln!(out, "    del_soa_{g_idx}_{d_idx}_1: [f64; {k}],");
                    }
                    DelayStorage::ShiftArray(m) => {
                        let _ = writeln!(out, "    del_soa_{g_idx}_{d_idx}: [[f64; {k}]; {m}],");
                    }
                    DelayStorage::RingBuffer { .. } => {
                        if let Some((owner_d, _, _)) = layout.soa_ring_storage(g_idx, d_idx)
                            && owner_d == d_idx
                        {
                            let _ = writeln!(out, "    del_soa_{g_idx}_{d_idx}: [Vec<f64>; {k}],");
                            let _ = writeln!(out, "    del_soa_{g_idx}_{d_idx}_iota: usize,");
                        }
                    }
                }
            }
        }
    }

    // Non-SoA recursive states.
    for rg in &graph.rec_groups {
        for lane in 0..rg.width {
            if !layout.rec_soa.contains_key(&(rg.id, lane)) {
                let _ = writeln!(out, "    rec_{}_{lane}: f64,", rg.id.0);
            }
        }
    }

    // Non-SoA delay states.
    for dp in &compiled.delay_plans {
        if layout.delay_soa.contains_key(&dp.node) {
            continue;
        }
        let id = dp.node.0;
        match dp.storage {
            DelayStorage::Zero => {}
            DelayStorage::Scalar1 => {
                let _ = writeln!(out, "    del_{id}: f64,");
            }
            DelayStorage::Scalar2 => {
                let _ = writeln!(out, "    del_{id}_0: f64,");
                let _ = writeln!(out, "    del_{id}_1: f64,");
            }
            DelayStorage::ShiftArray(m) => {
                let _ = writeln!(out, "    del_{id}: [f64; {m}],");
            }
            DelayStorage::RingBuffer { cap, .. } => {
                if layout.inline_rings.contains(&dp.node) {
                    let padded = cap + 2;
                    let _ = writeln!(out, "    del_{id}: [f64; {padded}],");
                } else {
                    let _ = writeln!(out, "    del_{id}: Vec<f64>,");
                }
                let _ = writeln!(out, "    del_{id}_iota: usize,");
            }
        }
    }

    // Preallocated heap scratch if aggregate chunk scratch exceeds the 16 KiB stack cap.
    if let Some(cs) = &compiled.chunk_schedule
        && !cs.scratch_on_stack
    {
        for idx in 0..cs.scratch_nodes.len() {
            let _ = writeln!(out, "    scratch_{idx}: Vec<f64>,");
        }
        for idx in 0..compiled.midi_usage.distinct_signals.len() {
            let _ = writeln!(out, "    midi_stg_{idx}: Vec<f64>,");
        }
    }

    // Compiler-managed sample-accurate functional MIDI state (emitted only when MIDI survives).
    let mu = &compiled.midi_usage;
    let fn_midi_q_cap = if ctx.program.functional_midi.is_some() {
        1024usize
    } else {
        256usize
    };
    if !mu.is_empty() {
        let _ = writeln!(out, "    fn_midi_q_off: [u32; {fn_midi_q_cap}],");
        let _ = writeln!(out, "    fn_midi_q_st: [u8; {fn_midi_q_cap}],");
        let _ = writeln!(out, "    fn_midi_q_d1: [u8; {fn_midi_q_cap}],");
        let _ = writeln!(out, "    fn_midi_q_d2: [u8; {fn_midi_q_cap}],");
        let _ = writeln!(out, "    fn_midi_q_val: [f64; {fn_midi_q_cap}],");
        let _ = writeln!(out, "    fn_midi_q_has_val: [bool; {fn_midi_q_cap}],");
        out.push_str("    fn_midi_q_len: usize,\n");
        out.push_str("    fn_midi_q_fresh: bool,\n");
        out.push_str("    fn_midi_cursor: usize,\n");
        out.push_str("    fn_midi_sample_pos: u32,\n");
        out.push_str("    fn_midi_block_len: u32,\n");
        out.push_str("    fn_midi_overflow_rel: [u64; 2],\n");
        out.push_str("    fn_midi_overflow_panic: bool,\n");
        out.push_str("    fn_midi_overflow_flushed: bool,\n");
        if mu.uses_mono {
            out.push_str("    fn_midi_mono_stack_note: [u8; 128],\n");
            out.push_str("    fn_midi_mono_stack_vel: [f64; 128],\n");
            out.push_str("    fn_midi_mono_stack_len: usize,\n");
            out.push_str("    fn_midi_mono_gate: f64,\n");
            out.push_str("    fn_midi_mono_note: f64,\n");
            out.push_str("    fn_midi_mono_freq: f64,\n");
            out.push_str("    fn_midi_mono_vel: f64,\n");
            out.push_str("    fn_midi_mono_trig: f64,\n");
        }
        if mu.uses_bend {
            out.push_str("    fn_midi_bend: f64,\n");
        }
        if mu.uses_aftertouch {
            out.push_str("    fn_midi_aftertouch: f64,\n");
        }
        if !mu.used_ccs.is_empty() {
            let k = mu.used_ccs.len();
            let _ = writeln!(out, "    fn_midi_cc: [f64; {k}],");
            let _ = writeln!(out, "    fn_midi_overflow_cc_has: [bool; {k}],");
            let _ = writeln!(out, "    fn_midi_overflow_cc_val: [f64; {k}],");
        }
        if mu.poly_voice_count > 0 {
            let v = mu.poly_voice_count;
            let _ = writeln!(out, "    fn_midi_v_gate: [f64; {v}],");
            let _ = writeln!(out, "    fn_midi_v_note: [f64; {v}],");
            let _ = writeln!(out, "    fn_midi_v_freq: [f64; {v}],");
            let _ = writeln!(out, "    fn_midi_v_vel: [f64; {v}],");
            let _ = writeln!(out, "    fn_midi_v_trig: [f64; {v}],");
            let _ = writeln!(out, "    fn_midi_v_age: [u64; {v}],");
            out.push_str("    fn_midi_age_seq: u64,\n");
        }
    }

    if ctx.program.functional_midi.is_some() {
        out.push_str("    use_midi_in: Vec<GedkMidiEv>,\n");
        out.push_str("    use_midi_in_fresh: bool,\n");
        out.push_str("    use_midi_out: Vec<GedkMidiEv>,\n");
        out.push_str("    use_midi_out_budget: usize,\n");
        out.push_str("    use_midi_dropped: u32,\n");
    }
    out.push_str("}\n\n");
}

fn emit_constants_and_lifecycle(ctx: &EmitRustContext<'_>, layout: &StateLayout, out: &mut String) {
    let compiled = ctx.compiled;
    let graph = &compiled.graph;

    let _ = writeln!(out, "    pub const NUM_INPUTS: usize = {};", ctx.num_inputs);
    let _ = writeln!(
        out,
        "    pub const NUM_OUTPUTS: usize = {};",
        ctx.num_outputs
    );
    let _ = writeln!(
        out,
        "    pub const NUM_PARAMS: usize = {};",
        ctx.params.len()
    );
    let _ = writeln!(
        out,
        "    pub const NUM_METERS: usize = {};",
        ctx.panel.meters.len()
    );
    let _ = writeln!(
        out,
        "    pub const NUM_DISPLAY_BUFFERS: usize = {};",
        ctx.panel.displays.len()
    );
    let is_instrument = ctx.num_inputs == 0 && !compiled.midi_usage.is_empty();
    let _ = writeln!(
        out,
        "    pub const IS_INSTRUMENT: bool = {is_instrument};\n"
    );

    // `new()`
    out.push_str("    pub fn new() -> Self {\n");
    out.push_str("        Self {\n");
    out.push_str("            sliders: [");
    for (i, p) in ctx.params.iter().enumerate() {
        if i > 0 {
            out.push_str(", ");
        }
        out.push_str(&f64_lit(p.default));
    }
    out.push_str("],\n");
    out.push_str("            slider_dirty: true,\n");
    out.push_str("            transport_dirty: true,\n");
    out.push_str("            has_initialized: false,\n");
    out.push_str("            rng_state: gedk_splitmix64(0x9E37_79B9_7F4A_7C15_u64),\n");
    out.push_str("            srate: 48_000.0_f64,\n");
    let _ = writeln!(
        out,
        "            num_ch: {},",
        f64_lit(ctx.num_inputs.max(ctx.num_outputs) as f64)
    );
    out.push_str(
        "            samplesblock: 64.0_f64,
            host_block_size: None,\n",
    );
    out.push_str("            tempo: 120.0_f64,\n");
    out.push_str("            play_state: 0.0_f64,\n");
    out.push_str("            play_position: 0.0_f64,\n");
    out.push_str("            beat_position: 0.0_f64,\n");
    out.push_str("            ts_num: 4.0_f64,\n");
    out.push_str("            ts_denom: 4.0_f64,\n");
    out.push_str("            pdc_delay: 0.0_f64,\n");
    out.push_str("            ext_noinit: 0.0_f64,\n");
    out.push_str("            ext_tail_size: 0.0_f64,\n");
    out.push_str("            ext_gr_meter: 0.0_f64,\n");
    out.push_str("            midi_in: GedkMidiList::new(),\n");
    out.push_str("            midi_in_pos: 0,\n");
    out.push_str("            midi_in_fresh: false,\n");
    out.push_str("            midi_out: GedkMidiList::new(),\n");
    let _ = writeln!(
        out,
        "            meters: [0.0_f64; {}],",
        ctx.panel.meters.len()
    );
    let mut fft_disp_init: HashMap<usize, f64> = HashMap::new();
    for tap in &graph.taps {
        if let TapKind::DisplayFftMagnitude {
            buffer_id,
            db,
            floor,
            ..
        } = &tap.kind
            && let Some(&d_idx) = layout.display_index_by_buffer.get(buffer_id)
        {
            fft_disp_init.insert(d_idx, if *db { *floor } else { 0.0_f64 });
        }
    }
    for d in &ctx.panel.displays {
        let init_v = fft_disp_init.get(&d.index).copied().unwrap_or(0.0_f64);
        let _ = writeln!(
            out,
            "            disp_{}: vec![{}; {}],",
            d.index,
            f64_lit(init_v),
            d.length
        );
        let _ = writeln!(out, "            disp_{}_pos: 0,", d.index);
    }
    for (t_idx, tap) in graph.taps.iter().enumerate() {
        if let TapKind::DisplayFftMagnitude { size, window, .. } = &tap.kind {
            let half = *size / 2;
            let _ = writeln!(out, "            fft_{t_idx}_ring: vec![0.0_f64; {size}],");
            if *window == FftWindow::Rect {
                let _ = writeln!(out, "            fft_{t_idx}_win: Vec::new(),");
            } else {
                let win_expr = match window {
                    FftWindow::Hann => {
                        format!(
                            "0.5_f64 - 0.5_f64 * f64::cos(2.0_f64 * std::f64::consts::PI * (n as f64) / ({size}.0_f64))"
                        )
                    }
                    FftWindow::Hamming => {
                        format!(
                            "0.54_f64 - 0.46_f64 * f64::cos(2.0_f64 * std::f64::consts::PI * (n as f64) / ({size}.0_f64))"
                        )
                    }
                    FftWindow::Blackman => {
                        format!(
                            "0.42_f64 - 0.5_f64 * f64::cos(2.0_f64 * std::f64::consts::PI * (n as f64) / ({size}.0_f64)) + 0.08_f64 * f64::cos(4.0_f64 * std::f64::consts::PI * (n as f64) / ({size}.0_f64))"
                        )
                    }
                    FftWindow::Rect => unreachable!(),
                };
                let _ = writeln!(
                    out,
                    "            fft_{t_idx}_win: (0..{size}usize).map(|n| {win_expr}).collect(),"
                );
            }
            let _ = writeln!(out, "            fft_{t_idx}_re: vec![0.0_f64; {half}],");
            let _ = writeln!(out, "            fft_{t_idx}_im: vec![0.0_f64; {half}],");
            let _ = writeln!(
                out,
                "            fft_{t_idx}_smooth: vec![0.0_f64; {half}],"
            );
            let _ = writeln!(out, "            fft_{t_idx}_wpos: 0,");
            let _ = writeln!(out, "            fft_{t_idx}_cnt: {size},");
            let _ = writeln!(out, "            fft_{t_idx}_seeded: false,");
        }
    }

    let mut cached_sorted: Vec<SigId> = layout.cached_nodes.iter().copied().collect();
    cached_sorted.sort_unstable();
    for id in &cached_sorted {
        let _ = writeln!(out, "            c_{}: 0.0_f64,", id.0);
    }
    for tp in &compiled.table_plans {
        let _ = writeln!(
            out,
            "            tbl_{}: vec![0.0_f64; {}],",
            tp.table, tp.size
        );
    }
    if let Some(cs) = &compiled.chunk_schedule {
        for (g_idx, grp) in cs.soa_groups.iter().enumerate() {
            let k = grp.width;
            for slot_idx in 0..grp.lane_rec_states.len() {
                let _ = writeln!(
                    out,
                    "            rec_soa_{g_idx}_{slot_idx}: [0.0_f64; {k}],"
                );
            }
            for (d_idx, d_nodes) in grp.lane_delays.iter().enumerate() {
                let dp = &layout.delay_plans[&d_nodes[0]];
                match dp.storage {
                    DelayStorage::Zero => {}
                    DelayStorage::Scalar1 => {
                        let _ =
                            writeln!(out, "            del_soa_{g_idx}_{d_idx}: [0.0_f64; {k}],");
                    }
                    DelayStorage::Scalar2 => {
                        let _ = writeln!(
                            out,
                            "            del_soa_{g_idx}_{d_idx}_0: [0.0_f64; {k}],"
                        );
                        let _ = writeln!(
                            out,
                            "            del_soa_{g_idx}_{d_idx}_1: [0.0_f64; {k}],"
                        );
                    }
                    DelayStorage::ShiftArray(m) => {
                        let _ = writeln!(
                            out,
                            "            del_soa_{g_idx}_{d_idx}: [[0.0_f64; {k}]; {m}],"
                        );
                    }
                    DelayStorage::RingBuffer { .. } => {
                        if let Some((owner_d, max_cap, _)) = layout.soa_ring_storage(g_idx, d_idx)
                            && owner_d == d_idx
                        {
                            let _ = writeln!(
                                out,
                                "            del_soa_{g_idx}_{d_idx}: std::array::from_fn(|_| vec![0.0_f64; {max_cap}]),"
                            );
                            let _ = writeln!(out, "            del_soa_{g_idx}_{d_idx}_iota: 0,");
                        }
                    }
                }
            }
        }
    }
    for rg in &graph.rec_groups {
        for lane in 0..rg.width {
            if !layout.rec_soa.contains_key(&(rg.id, lane)) {
                let _ = writeln!(out, "            rec_{}_{lane}: 0.0_f64,", rg.id.0);
            }
        }
    }
    for dp in &compiled.delay_plans {
        if layout.delay_soa.contains_key(&dp.node) {
            continue;
        }
        let id = dp.node.0;
        match dp.storage {
            DelayStorage::Zero => {}
            DelayStorage::Scalar1 => {
                let _ = writeln!(out, "            del_{id}: 0.0_f64,");
            }
            DelayStorage::Scalar2 => {
                let _ = writeln!(out, "            del_{id}_0: 0.0_f64,");
                let _ = writeln!(out, "            del_{id}_1: 0.0_f64,");
            }
            DelayStorage::ShiftArray(m) => {
                let _ = writeln!(out, "            del_{id}: [0.0_f64; {m}],");
            }
            DelayStorage::RingBuffer { cap, .. } => {
                if layout.inline_rings.contains(&dp.node) {
                    let padded = cap + 2;
                    let _ = writeln!(out, "            del_{id}: [0.0_f64; {padded}],");
                } else {
                    let _ = writeln!(out, "            del_{id}: vec![0.0_f64; {cap}],");
                }
                let _ = writeln!(out, "            del_{id}_iota: 0,");
            }
        }
    }
    if let Some(cs) = &compiled.chunk_schedule
        && !cs.scratch_on_stack
    {
        for idx in 0..cs.scratch_nodes.len() {
            let _ = writeln!(
                out,
                "            scratch_{idx}: vec![0.0_f64; {}],",
                cs.chunk_size
            );
        }
        for idx in 0..compiled.midi_usage.distinct_signals.len() {
            let _ = writeln!(
                out,
                "            midi_stg_{idx}: vec![0.0_f64; {}],",
                cs.chunk_size
            );
        }
    }
    let mu = &compiled.midi_usage;
    let fn_midi_q_cap = if ctx.program.functional_midi.is_some() {
        1024usize
    } else {
        256usize
    };
    if !mu.is_empty() {
        let _ = writeln!(out, "            fn_midi_q_off: [0; {fn_midi_q_cap}],");
        let _ = writeln!(out, "            fn_midi_q_st: [0; {fn_midi_q_cap}],");
        let _ = writeln!(out, "            fn_midi_q_d1: [0; {fn_midi_q_cap}],");
        let _ = writeln!(out, "            fn_midi_q_d2: [0; {fn_midi_q_cap}],");
        let _ = writeln!(
            out,
            "            fn_midi_q_val: [0.0_f64; {fn_midi_q_cap}],"
        );
        let _ = writeln!(
            out,
            "            fn_midi_q_has_val: [false; {fn_midi_q_cap}],"
        );
        out.push_str("            fn_midi_q_len: 0,\n");
        out.push_str("            fn_midi_q_fresh: false,\n");
        out.push_str("            fn_midi_cursor: 0,\n");
        out.push_str("            fn_midi_sample_pos: 0,\n");
        out.push_str("            fn_midi_block_len: 0,\n");
        out.push_str("            fn_midi_overflow_rel: [0; 2],\n");
        out.push_str("            fn_midi_overflow_panic: false,\n");
        out.push_str("            fn_midi_overflow_flushed: false,\n");
        if mu.uses_mono {
            out.push_str("            fn_midi_mono_stack_note: [0; 128],\n");
            out.push_str("            fn_midi_mono_stack_vel: [0.0_f64; 128],\n");
            out.push_str("            fn_midi_mono_stack_len: 0,\n");
            out.push_str("            fn_midi_mono_gate: 0.0_f64,\n");
            out.push_str("            fn_midi_mono_note: 60.0_f64,\n");
            out.push_str("            fn_midi_mono_freq: 261.6255653005986_f64,\n");
            out.push_str("            fn_midi_mono_vel: 0.0_f64,\n");
            out.push_str("            fn_midi_mono_trig: 0.0_f64,\n");
        }
        if mu.uses_bend {
            out.push_str("            fn_midi_bend: 0.0_f64,\n");
        }
        if mu.uses_aftertouch {
            out.push_str("            fn_midi_aftertouch: 0.0_f64,\n");
        }
        if !mu.used_ccs.is_empty() {
            let k = mu.used_ccs.len();
            let _ = writeln!(out, "            fn_midi_cc: [0.0_f64; {k}],");
            let _ = writeln!(out, "            fn_midi_overflow_cc_has: [false; {k}],");
            let _ = writeln!(out, "            fn_midi_overflow_cc_val: [0.0_f64; {k}],");
        }
        if mu.poly_voice_count > 0 {
            let v = mu.poly_voice_count;
            let _ = writeln!(out, "            fn_midi_v_gate: [0.0_f64; {v}],");
            let _ = writeln!(out, "            fn_midi_v_note: [60.0_f64; {v}],");
            let _ = writeln!(
                out,
                "            fn_midi_v_freq: [261.6255653005986_f64; {v}],"
            );
            let _ = writeln!(out, "            fn_midi_v_vel: [0.0_f64; {v}],");
            let _ = writeln!(out, "            fn_midi_v_trig: [0.0_f64; {v}],");
            let _ = writeln!(out, "            fn_midi_v_age: [0; {v}],");
            out.push_str("            fn_midi_age_seq: 0,\n");
        }
    }
    if ctx.program.functional_midi.is_some() {
        out.push_str("            use_midi_in: Vec::with_capacity(GEDK_MIDI_MAX_EVENTS),\n");
        out.push_str("            use_midi_in_fresh: false,\n");
        out.push_str("            use_midi_out: Vec::with_capacity(GEDK_MIDI_MAX_EVENTS),\n");
        out.push_str("            use_midi_out_budget: GEDK_MIDI_MAX_EVENTS,\n");
        out.push_str("            use_midi_dropped: 0,\n");
    }
    out.push_str("        }\n    }\n\n");

    // `zero_dsp_state`
    out.push_str("    fn zero_dsp_state(&mut self) {\n");
    out.push_str("        self.ext_gr_meter = 0.0_f64;\n");
    out.push_str("        self.meters.fill(0.0_f64);\n");
    for d in &ctx.panel.displays {
        let init_v = fft_disp_init.get(&d.index).copied().unwrap_or(0.0_f64);
        let _ = writeln!(
            out,
            "        self.disp_{}.fill({});",
            d.index,
            f64_lit(init_v)
        );
        let _ = writeln!(out, "        self.disp_{}_pos = 0;", d.index);
    }
    for (t_idx, tap) in graph.taps.iter().enumerate() {
        if let TapKind::DisplayFftMagnitude { size, .. } = &tap.kind {
            let _ = writeln!(out, "        self.fft_{t_idx}_ring.fill(0.0_f64);");
            let _ = writeln!(out, "        self.fft_{t_idx}_smooth.fill(0.0_f64);");
            let _ = writeln!(out, "        self.fft_{t_idx}_wpos = 0;");
            let _ = writeln!(out, "        self.fft_{t_idx}_cnt = {size};");
            let _ = writeln!(out, "        self.fft_{t_idx}_seeded = false;");
        }
    }
    if let Some(cs) = &compiled.chunk_schedule {
        for (g_idx, grp) in cs.soa_groups.iter().enumerate() {
            let k = grp.width;
            for slot_idx in 0..grp.lane_rec_states.len() {
                let _ = writeln!(
                    out,
                    "        self.rec_soa_{g_idx}_{slot_idx} = [0.0_f64; {k}];"
                );
            }
            for (d_idx, d_nodes) in grp.lane_delays.iter().enumerate() {
                let dp = &layout.delay_plans[&d_nodes[0]];
                match dp.storage {
                    DelayStorage::Zero => {}
                    DelayStorage::Scalar1 => {
                        let _ = writeln!(
                            out,
                            "        self.del_soa_{g_idx}_{d_idx} = [0.0_f64; {k}];"
                        );
                    }
                    DelayStorage::Scalar2 => {
                        let _ = writeln!(
                            out,
                            "        self.del_soa_{g_idx}_{d_idx}_0 = [0.0_f64; {k}];"
                        );
                        let _ = writeln!(
                            out,
                            "        self.del_soa_{g_idx}_{d_idx}_1 = [0.0_f64; {k}];"
                        );
                    }
                    DelayStorage::ShiftArray(m) => {
                        let _ = writeln!(
                            out,
                            "        self.del_soa_{g_idx}_{d_idx} = [[0.0_f64; {k}]; {m}];"
                        );
                    }
                    DelayStorage::RingBuffer { .. } => {
                        if let Some((owner_d, _, _)) = layout.soa_ring_storage(g_idx, d_idx)
                            && owner_d == d_idx
                        {
                            let _ = writeln!(
                                out,
                                "        for __dl in &mut self.del_soa_{g_idx}_{d_idx} {{ __dl.fill(0.0_f64); }}"
                            );
                            let _ = writeln!(out, "        self.del_soa_{g_idx}_{d_idx}_iota = 0;");
                        }
                    }
                }
            }
        }
    }
    for rg in &graph.rec_groups {
        for lane in 0..rg.width {
            if !layout.rec_soa.contains_key(&(rg.id, lane)) {
                let _ = writeln!(out, "        self.rec_{}_{lane} = 0.0_f64;", rg.id.0);
            }
        }
    }
    for dp in &compiled.delay_plans {
        if layout.delay_soa.contains_key(&dp.node) {
            continue;
        }
        let id = dp.node.0;
        match dp.storage {
            DelayStorage::Zero => {}
            DelayStorage::Scalar1 => {
                let _ = writeln!(out, "        self.del_{id} = 0.0_f64;");
            }
            DelayStorage::Scalar2 => {
                let _ = writeln!(out, "        self.del_{id}_0 = 0.0_f64;");
                let _ = writeln!(out, "        self.del_{id}_1 = 0.0_f64;");
            }
            DelayStorage::ShiftArray(m) => {
                let _ = writeln!(out, "        self.del_{id} = [0.0_f64; {m}];");
            }
            DelayStorage::RingBuffer { .. } => {
                let _ = writeln!(out, "        self.del_{id}.fill(0.0_f64);");
                let _ = writeln!(out, "        self.del_{id}_iota = 0;");
            }
        }
    }
    if !compiled.midi_usage.is_empty() {
        out.push_str("        self.zero_fn_midi_voice_state();\n");
    }
    out.push_str("    }\n\n");

    // `set_voice_seed`, `init`, `reset`, `set_param`, `get_param`, `apply_sliders`, `set_transport`, `begin_block`
    out.push_str(
        "    pub fn set_voice_seed(&mut self, voice_index: u32) {\n\
         \x20       let mix = 0x9E37_79B9_7F4A_7C15_u64\n\
         \x20           ^ ((voice_index as u64).wrapping_add(1).wrapping_mul(0xBF58_476D_1CE4_E5B9_u64));\n\
         \x20       self.rng_state = gedk_splitmix64(mix);\n\
         \x20   }\n\n\
         \x20   pub fn init(&mut self, sample_rate: f64) {\n\
         \x20       self.srate = sample_rate;\n\
         \x20       if !self.has_initialized || self.ext_noinit == 0.0_f64 {\n\
         \x20           self.zero_dsp_state();\n\
         \x20       }\n\
         \x20       self.eval_init();\n\
         \x20       self.eval_slider_only();\n\
         \x20       self.eval_transport_only();\n\
         \x20       self.eval_slider_and_transport();\n\
         \x20       self.slider_dirty = false;\n\
         \x20       self.transport_dirty = false;\n\
         \x20       self.has_initialized = true;\n\
         \x20   }\n\n\
         \x20   pub fn reset(&mut self) {\n\
         \x20       self.zero_dsp_state();\n\
         \x20       self.midi_in.clear();\n\
         \x20       self.midi_in_pos = 0;\n\
         \x20       self.midi_in_fresh = false;\n\
         \x20       self.midi_out.clear();\n\
         \x20       self.midi_in.dropped = 0;\n\
         \x20       self.midi_out.dropped = 0;\n",
    );
    if !compiled.midi_usage.is_empty() {
        out.push_str("        self.clear_fn_midi_queue();\n");
        out.push_str("        self.fn_midi_q_fresh = false;\n");
    }
    if ctx.program.functional_midi.is_some() {
        out.push_str("        self.use_midi_in.clear();\n");
        out.push_str("        self.use_midi_in_fresh = false;\n");
        out.push_str("        self.use_midi_out.clear();\n");
        out.push_str("        self.use_midi_out_budget = GEDK_MIDI_MAX_EVENTS;\n");
        out.push_str("        self.use_midi_dropped = 0;\n");
    }
    out.push_str(
        "        self.eval_init();\n\
         \x20       self.eval_slider_only();\n\
         \x20       self.eval_transport_only();\n\
         \x20       self.eval_slider_and_transport();\n\
         \x20       self.slider_dirty = false;\n\
         \x20       self.transport_dirty = false;\n\
         \x20       self.has_initialized = true;\n\
         \x20   }\n\n",
    );
    out.push_str(
        "    pub fn set_param(&mut self, index: usize, value: f64) {\n\
         \x20       if let Some(slot) = self.sliders.get_mut(index) {\n\
         \x20           if slot.to_bits() != value.to_bits() {\n\
         \x20               *slot = value;\n\
         \x20               self.slider_dirty = true;\n\
         \x20           }\n\
         \x20       }\n\
         \x20   }\n\n\
         \x20   pub fn get_param(&self, index: usize) -> f64 {\n\
         \x20       self.sliders.get(index).copied().unwrap_or(0.0_f64)\n\
         \x20   }\n\n\
         \x20   pub fn apply_sliders(&mut self) {\n\
         \x20       self.slider_dirty = false;\n\
         \x20       self.eval_slider_only();\n\
         \x20       if self.transport_dirty {\n\
         \x20           self.transport_dirty = false;\n\
         \x20           self.eval_transport_only();\n\
         \x20       }\n\
         \x20       self.eval_slider_and_transport();\n\
         \x20   }\n\n\
         \x20   pub fn set_transport(\n\
         \x20       &mut self,\n\
         \x20       tempo: f64,\n\
         \x20       play_state: i32,\n\
         \x20       play_position: f64,\n\
         \x20       beat_position: f64,\n\
         \x20       ts_num: i32,\n\
         \x20       ts_denom: i32,\n\
         \x20   ) {\n\
         \x20       let ps = play_state as f64;\n\
         \x20       let tn = ts_num as f64;\n\
         \x20       let td = ts_denom as f64;\n\
         \x20       if self.tempo.to_bits() != tempo.to_bits()\n\
         \x20           || self.play_state.to_bits() != ps.to_bits()\n\
         \x20           || self.play_position.to_bits() != play_position.to_bits()\n\
         \x20           || self.beat_position.to_bits() != beat_position.to_bits()\n\
         \x20           || self.ts_num.to_bits() != tn.to_bits()\n\
         \x20           || self.ts_denom.to_bits() != td.to_bits()\n\
         \x20       {\n\
         \x20           self.tempo = tempo;\n\
         \x20           self.play_state = ps;\n\
         \x20           self.play_position = play_position;\n\
         \x20           self.beat_position = beat_position;\n\
         \x20           self.ts_num = tn;\n\
         \x20           self.ts_denom = td;\n\
         \x20           self.transport_dirty = true;\n\
         \x20       }\n\
         \x20   }\n\n\
         \x20   pub fn set_host_block_size(&mut self, host_frames: usize) {\n\
         \x20       self.host_block_size = Some(host_frames);\n\
         \x20   }\n\n\
         \x20   pub fn begin_block(&mut self, samplesblock: usize) {\n\
         \x20       if !self.has_initialized {\n\
         \x20           let sr = self.srate;\n\
         \x20           self.init(sr);\n\
         \x20       }\n\
         \x20       if !self.midi_in_fresh {\n\
         \x20           self.midi_in.clear();\n\
         \x20           self.midi_in_pos = 0;\n\
         \x20       }\n\
         \x20       self.midi_in_fresh = false;\n\
         \x20       self.midi_out.clear();\n",
    );
    let uses_samplesblock = compiled
        .graph
        .nodes
        .iter()
        .any(|n| matches!(n, SigNode::Host(super::HostVar::SamplesBlock)));
    out.push_str(
        "        let sb = self.host_block_size.unwrap_or(samplesblock) as f64;\n\
         \x20       if self.samplesblock.to_bits() != sb.to_bits() {\n\
         \x20           self.samplesblock = sb;\n",
    );
    if uses_samplesblock {
        out.push_str("            self.transport_dirty = true;\n");
    }
    out.push_str("        }\n");
    if ctx.program.functional_midi.is_some() {
        if !compiled.midi_usage.is_empty() {
            out.push_str("        self.clear_fn_midi_queue();\n");
            out.push_str("        self.fn_midi_q_fresh = true;\n");
            out.push_str("        self.run_use_midi_block();\n");
            out.push_str("        self.begin_fn_midi_block(samplesblock);\n");
        } else {
            out.push_str("        self.run_use_midi_block();\n");
        }
    } else if !compiled.midi_usage.is_empty() {
        out.push_str("        self.begin_fn_midi_block(samplesblock);\n");
    }
    out.push_str(
        "        self.flush_dirty_block_rates();\n\
         \x20   }\n\n\
         \x20   #[inline]\n\
         \x20   fn flush_dirty_block_rates(&mut self) {\n\
         \x20       let sd = self.slider_dirty;\n\
         \x20       let td = self.transport_dirty;\n\
         \x20       if sd {\n\
         \x20           self.slider_dirty = false;\n\
         \x20           self.eval_slider_only();\n\
         \x20       }\n\
         \x20       if td {\n\
         \x20           self.transport_dirty = false;\n\
         \x20           self.eval_transport_only();\n\
         \x20       }\n\
         \x20       if sd || td {\n\
         \x20           self.eval_slider_and_transport();\n\
         \x20       }\n\
         \x20   }\n\n",
    );
}

fn emit_midi_helpers(ctx: &EmitRustContext<'_>, out: &mut String) {
    let mu = &ctx.compiled.midi_usage;
    if mu.is_empty() {
        return;
    }

    // `clear_fn_midi_queue`
    out.push_str("    fn clear_fn_midi_queue(&mut self) {\n");
    out.push_str("        self.fn_midi_q_len = 0;\n");
    out.push_str("        self.fn_midi_cursor = 0;\n");
    out.push_str("        self.fn_midi_sample_pos = 0;\n");
    out.push_str("        self.fn_midi_block_len = 0;\n");
    out.push_str("        self.fn_midi_overflow_rel = [0; 2];\n");
    out.push_str("        self.fn_midi_overflow_panic = false;\n");
    out.push_str("        self.fn_midi_overflow_flushed = false;\n");
    if !mu.used_ccs.is_empty() {
        out.push_str("        self.fn_midi_overflow_cc_has.fill(false);\n");
    }
    out.push_str("    }\n\n");

    // `zero_fn_midi_voice_state` (preserves fresh queued events pushed before initial `init`)
    out.push_str("    fn zero_fn_midi_voice_state(&mut self) {\n");
    out.push_str("        self.fn_midi_cursor = 0;\n");
    out.push_str("        self.fn_midi_sample_pos = 0;\n");
    out.push_str("        self.fn_midi_block_len = 0;\n");
    out.push_str("        self.fn_midi_overflow_flushed = false;\n");
    if mu.uses_mono {
        out.push_str("        self.fn_midi_mono_stack_len = 0;\n");
        out.push_str("        self.fn_midi_mono_gate = 0.0_f64;\n");
        out.push_str("        self.fn_midi_mono_note = 60.0_f64;\n");
        out.push_str("        self.fn_midi_mono_freq = 261.6255653005986_f64;\n");
        out.push_str("        self.fn_midi_mono_vel = 0.0_f64;\n");
        out.push_str("        self.fn_midi_mono_trig = 0.0_f64;\n");
    }
    if mu.uses_bend {
        out.push_str("        self.fn_midi_bend = 0.0_f64;\n");
    }
    if mu.uses_aftertouch {
        out.push_str("        self.fn_midi_aftertouch = 0.0_f64;\n");
    }
    if !mu.used_ccs.is_empty() {
        out.push_str("        self.fn_midi_cc.fill(0.0_f64);\n");
    }
    if mu.poly_voice_count > 0 {
        out.push_str("        self.fn_midi_v_gate.fill(0.0_f64);\n");
        out.push_str("        self.fn_midi_v_note.fill(60.0_f64);\n");
        out.push_str("        self.fn_midi_v_freq.fill(261.6255653005986_f64);\n");
        out.push_str("        self.fn_midi_v_vel.fill(0.0_f64);\n");
        out.push_str("        self.fn_midi_v_trig.fill(0.0_f64);\n");
        out.push_str("        self.fn_midi_v_age.fill(0);\n");
        out.push_str("        self.fn_midi_age_seq = 0;\n");
    }
    out.push_str("    }\n\n");

    // Helper: map CC number -> slot index
    if !mu.used_ccs.is_empty() {
        out.push_str("    #[inline]\n    fn fn_midi_cc_slot(cc: u8) -> Option<usize> {\n        match cc {\n");
        for (slot, &cc) in mu.used_ccs.iter().enumerate() {
            let _ = writeln!(out, "            {cc} => Some({slot}),");
        }
        out.push_str("            _ => None,\n        }\n    }\n\n");
    }

    // Helper: bounded age compaction for polyphonic voice allocator
    if mu.poly_voice_count > 0 {
        let v = mu.poly_voice_count;
        let _ = write!(
            out,
            "    #[inline]\n\
             \x20   fn fn_midi_next_age(&mut self) -> u64 {{\n\
             \x20       self.fn_midi_age_seq += 1;\n\
             \x20       if self.fn_midi_age_seq >= 1_000_000_000 {{\n\
             \x20           let mut ranks = [0u64; {v}];\n\
             \x20           for i in 0..{v} {{\n\
             \x20               let mut r = 1u64;\n\
             \x20               for j in 0..{v} {{\n\
             \x20                   if self.fn_midi_v_age[j] < self.fn_midi_v_age[i]\n\
             \x20                       || (self.fn_midi_v_age[j] == self.fn_midi_v_age[i] && j < i)\n\
             \x20                   {{\n\
             \x20                       r += 1;\n\
             \x20                   }}\n\
             \x20               }}\n\
             \x20               ranks[i] = r;\n\
             \x20           }}\n\
             \x20           self.fn_midi_v_age = ranks;\n\
             \x20           self.fn_midi_age_seq = {v}u64 + 1;\n\
             \x20       }}\n\
             \x20       self.fn_midi_age_seq\n\
             \x20   }}\n\n"
        );
    }

    // `admit_fn_midi_event`: direct pre-drop filtering + 256-slot priority admission
    out.push_str(
        "    #[inline]\n\
         \x20   fn fn_midi_is_release_or_panic(st: u8, d1: u8, d2: u8) -> bool {\n\
         \x20       st == 0x80 || (st == 0x90 && d2 == 0) || (st == 0xB0 && (d1 == 120 || d1 == 123))\n\
         \x20   }\n\n\
         \x20   fn fn_midi_dropped_reset(&mut self) -> u32 {\n\
         \x20       0\n\
         \x20   }\n\n\
         \x20   fn admit_fn_midi_event(&mut self, offset: u32, msg1: u8, msg2: u8, msg3: u8) {\n\
         \x20       self.admit_fn_midi_event_opt(offset, msg1, msg2, msg3, false, 0.0_f64);\n\
         \x20   }\n\n\
         \x20   fn admit_fn_midi_event_f64(&mut self, offset: u32, msg1: u8, msg2: u8, msg3: u8, val: f64) {\n\
         \x20       self.admit_fn_midi_event_opt(offset, msg1, msg2, msg3, true, val);\n\
         \x20   }\n\n\
         \x20   fn admit_fn_midi_event_opt(&mut self, offset: u32, msg1: u8, msg2: u8, msg3: u8, has_val: bool, val: f64) {\n\
         \x20       let st = msg1 & 0xF0;\n\
         \x20       let d1 = msg2 & 0x7F;\n\
         \x20       let d2 = msg3 & 0x7F;\n\
         \x20       let is_note_on = st == 0x90 && d2 > 0;\n\
         \x20       let is_note_off = st == 0x80 || (st == 0x90 && d2 == 0);\n\
         \x20       let is_panic = st == 0xB0 && (d1 == 120 || d1 == 123);\n",
    );
    let cc_slot_expr = if mu.used_ccs.is_empty() {
        "None::<usize>"
    } else {
        "if st == 0xB0 { Self::fn_midi_cc_slot(d1) } else { None }"
    };
    let _ = writeln!(out, "        let cc_slot = {cc_slot_expr};");
    let _ = writeln!(
        out,
        "        let relevant = ((is_note_on || is_note_off || is_panic) && {}) || (st == 0xE0 && {}) || (st == 0xD0 && {}) || cc_slot.is_some();",
        mu.uses_notes(),
        mu.uses_bend,
        mu.uses_aftertouch
    );
    let fn_midi_q_cap = if ctx.program.functional_midi.is_some() {
        1024usize
    } else {
        256usize
    };
    let fn_midi_q_last = fn_midi_q_cap - 1;
    let _ = write!(
        out,
        "        if !relevant {{ return; }}\n\
         \x20       let rel_or_panic = is_note_off || is_panic;\n\
         \x20       if self.fn_midi_q_len < {fn_midi_q_cap} {{\n\
         \x20           let i = self.fn_midi_q_len;\n\
         \x20           self.fn_midi_q_off[i] = offset;\n\
         \x20           self.fn_midi_q_st[i] = st;\n\
         \x20           self.fn_midi_q_d1[i] = d1;\n\
         \x20           self.fn_midi_q_d2[i] = d2;\n\
         \x20           self.fn_midi_q_val[i] = val;\n\
         \x20           self.fn_midi_q_has_val[i] = has_val;\n\
         \x20           self.fn_midi_q_len = i + 1;\n\
         \x20           return;\n\
         \x20       }}\n\
         \x20       if rel_or_panic {{\n\
         \x20           let mut evict = None;\n\
         \x20           let mut idx = {fn_midi_q_cap}usize;\n\
         \x20           while idx > 0 {{\n\
         \x20               idx -= 1;\n\
         \x20               if !Self::fn_midi_is_release_or_panic(\n\
         \x20                   self.fn_midi_q_st[idx],\n\
         \x20                   self.fn_midi_q_d1[idx],\n\
         \x20                   self.fn_midi_q_d2[idx],\n\
         \x20               ) {{\n\
         \x20                   evict = Some(idx);\n\
         \x20                   break;\n\
         \x20               }}\n\
         \x20           }}\n\
         \x20           if let Some(e) = evict {{\n\
         \x20               for k in e..{fn_midi_q_last} {{\n\
         \x20                   self.fn_midi_q_off[k] = self.fn_midi_q_off[k + 1];\n\
         \x20                   self.fn_midi_q_st[k] = self.fn_midi_q_st[k + 1];\n\
         \x20                   self.fn_midi_q_d1[k] = self.fn_midi_q_d1[k + 1];\n\
         \x20                   self.fn_midi_q_d2[k] = self.fn_midi_q_d2[k + 1];\n\
         \x20                   self.fn_midi_q_val[k] = self.fn_midi_q_val[k + 1];\n\
         \x20                   self.fn_midi_q_has_val[k] = self.fn_midi_q_has_val[k + 1];\n\
         \x20               }}\n\
         \x20               self.fn_midi_q_off[{fn_midi_q_last}] = offset;\n\
         \x20               self.fn_midi_q_st[{fn_midi_q_last}] = st;\n\
         \x20               self.fn_midi_q_d1[{fn_midi_q_last}] = d1;\n\
         \x20               self.fn_midi_q_d2[{fn_midi_q_last}] = d2;\n\
         \x20               self.fn_midi_q_val[{fn_midi_q_last}] = val;\n\
         \x20               self.fn_midi_q_has_val[{fn_midi_q_last}] = has_val;\n\
         \x20           }} else {{\n\
         \x20               if is_note_off {{\n\
         \x20                   self.fn_midi_overflow_rel[(d1 >> 6) as usize] |= 1u64 << (d1 & 63);\n\
         \x20               }}\n\
         \x20               if is_panic {{\n\
         \x20                   self.fn_midi_overflow_panic = true;\n\
         \x20               }}\n"
    );
    if !mu.used_ccs.is_empty() {
        out.push_str(
            "                if let Some(slot) = cc_slot {\n\
             \x20                   self.fn_midi_overflow_cc_has[slot] = true;\n\
             \x20                   self.fn_midi_overflow_cc_val[slot] = if has_val { val } else { (d2 as f64) / 127.0_f64 };\n\
             \x20               }\n",
        );
    }
    out.push_str("            }\n        }\n    }\n\n");

    // `apply_fn_midi_note_off` (shared by Note-Off event and overflow release mask)
    if mu.uses_notes() {
        out.push_str("    fn apply_fn_midi_note_off(&mut self, d1: u8) {\n");
        if mu.uses_mono {
            out.push_str(
                "        let mut w = 0usize;\n\
                 \x20       for r in 0..self.fn_midi_mono_stack_len {\n\
                 \x20           if self.fn_midi_mono_stack_note[r] != d1 {\n\
                 \x20               self.fn_midi_mono_stack_note[w] = self.fn_midi_mono_stack_note[r];\n\
                 \x20               self.fn_midi_mono_stack_vel[w] = self.fn_midi_mono_stack_vel[r];\n\
                 \x20               w += 1;\n\
                 \x20           }\n\
                 \x20       }\n\
                 \x20       self.fn_midi_mono_stack_len = w;\n\
                 \x20       if w > 0 {\n\
                 \x20           let tn = self.fn_midi_mono_stack_note[w - 1] as f64;\n\
                 \x20           let tv = self.fn_midi_mono_stack_vel[w - 1];\n\
                 \x20           self.fn_midi_mono_gate = 1.0_f64;\n\
                 \x20           self.fn_midi_mono_note = tn;\n\
                 \x20           self.fn_midi_mono_freq = 440.0_f64 * f64::powf(2.0_f64, (tn - 69.0_f64) / 12.0_f64);\n\
                 \x20           self.fn_midi_mono_vel = tv;\n\
                 \x20       } else {\n\
                 \x20           self.fn_midi_mono_gate = 0.0_f64;\n\
                 \x20       }\n",
            );
        }
        if mu.poly_voice_count > 0 {
            let v = mu.poly_voice_count;
            let _ = write!(
                out,
                "        let pitch = d1 as f64;\n\
                 \x20       for v in 0..{v} {{\n\
                 \x20           if self.fn_midi_v_gate[v] > 0.5_f64 && self.fn_midi_v_note[v] == pitch {{\n\
                 \x20               self.fn_midi_v_gate[v] = 0.0_f64;\n\
                 \x20               self.fn_midi_v_age[v] = self.fn_midi_next_age();\n\
                 \x20           }}\n\
                 \x20       }}\n"
            );
        }
        out.push_str("    }\n\n");

        out.push_str("    fn apply_fn_midi_panic(&mut self) {\n");
        if mu.uses_mono {
            out.push_str("        self.fn_midi_mono_stack_len = 0;\n");
            out.push_str("        self.fn_midi_mono_gate = 0.0_f64;\n");
        }
        if mu.poly_voice_count > 0 {
            let v = mu.poly_voice_count;
            let _ = write!(
                out,
                "        for v in 0..{v} {{\n\
                 \x20           if self.fn_midi_v_gate[v] > 0.5_f64 {{\n\
                 \x20               self.fn_midi_v_gate[v] = 0.0_f64;\n\
                 \x20               self.fn_midi_v_age[v] = self.fn_midi_next_age();\n\
                 \x20           }}\n\
                 \x20       }}\n"
            );
        }
        out.push_str("    }\n\n");
    }

    // `apply_fn_midi_event`
    out.push_str("    fn apply_fn_midi_event(&mut self, st: u8, d1: u8, d2: u8, has_val: bool, raw_val: f64) {\n");
    if mu.uses_notes() {
        out.push_str("        if st == 0x90 && d2 > 0 {\n");
        out.push_str("            let nf = d1 as f64;\n");
        out.push_str(
            "            let freq = 440.0_f64 * f64::powf(2.0_f64, (nf - 69.0_f64) / 12.0_f64);\n",
        );
        out.push_str(
            "            let vel = if has_val { raw_val } else { (d2 as f64) / 127.0_f64 };\n",
        );
        if mu.uses_mono {
            out.push_str(
                "            let mut w = 0usize;\n\
                 \x20           for r in 0..self.fn_midi_mono_stack_len {\n\
                 \x20               if self.fn_midi_mono_stack_note[r] != d1 {\n\
                 \x20                   self.fn_midi_mono_stack_note[w] = self.fn_midi_mono_stack_note[r];\n\
                 \x20                   self.fn_midi_mono_stack_vel[w] = self.fn_midi_mono_stack_vel[r];\n\
                 \x20                   w += 1;\n\
                 \x20               }\n\
                 \x20           }\n\
                 \x20           if w < 128 {\n\
                 \x20               self.fn_midi_mono_stack_note[w] = d1;\n\
                 \x20               self.fn_midi_mono_stack_vel[w] = vel;\n\
                 \x20               w += 1;\n\
                 \x20           }\n\
                 \x20           self.fn_midi_mono_stack_len = w;\n\
                 \x20           self.fn_midi_mono_gate = 1.0_f64;\n\
                 \x20           self.fn_midi_mono_note = nf;\n\
                 \x20           self.fn_midi_mono_freq = freq;\n\
                 \x20           self.fn_midi_mono_vel = vel;\n\
                 \x20           self.fn_midi_mono_trig = 1.0_f64;\n",
            );
        }
        if mu.poly_voice_count > 0 {
            let v = mu.poly_voice_count;
            let _ = write!(
                out,
                "            let mut chosen = usize::MAX;\n\
                 \x20           for v in 0..{v} {{\n\
                 \x20               if self.fn_midi_v_gate[v] > 0.5_f64 && self.fn_midi_v_note[v] == nf {{\n\
                 \x20                   chosen = v;\n\
                 \x20                   break;\n\
                 \x20               }}\n\
                 \x20           }}\n\
                 \x20           if chosen == usize::MAX {{\n\
                 \x20               let mut best_age = u64::MAX;\n\
                 \x20               for v in 0..{v} {{\n\
                 \x20                   if self.fn_midi_v_gate[v] <= 0.5_f64 && self.fn_midi_v_age[v] < best_age {{\n\
                 \x20                       best_age = self.fn_midi_v_age[v];\n\
                 \x20                       chosen = v;\n\
                 \x20                   }}\n\
                 \x20               }}\n\
                 \x20           }}\n\
                 \x20           if chosen == usize::MAX {{\n\
                 \x20               let mut best_age = u64::MAX;\n\
                 \x20               for v in 0..{v} {{\n\
                 \x20                   if self.fn_midi_v_age[v] < best_age {{\n\
                 \x20                       best_age = self.fn_midi_v_age[v];\n\
                 \x20                       chosen = v;\n\
                 \x20                   }}\n\
                 \x20               }}\n\
                 \x20           }}\n\
                 \x20           self.fn_midi_v_gate[chosen] = 1.0_f64;\n\
                 \x20           self.fn_midi_v_note[chosen] = nf;\n\
                 \x20           self.fn_midi_v_freq[chosen] = freq;\n\
                 \x20           self.fn_midi_v_vel[chosen] = vel;\n\
                 \x20           self.fn_midi_v_trig[chosen] = 1.0_f64;\n\
                 \x20           self.fn_midi_v_age[chosen] = self.fn_midi_next_age();\n"
            );
        }
        out.push_str(
            "            return;\n\
             \x20       }\n\
             \x20       if st == 0x80 || (st == 0x90 && d2 == 0) {\n\
             \x20           self.apply_fn_midi_note_off(d1);\n\
             \x20           return;\n\
             \x20       }\n",
        );
    }
    if mu.uses_bend {
        out.push_str(
            "        if st == 0xE0 {\n\
             \x20           self.fn_midi_bend = if has_val {\n\
             \x20               raw_val\n\
             \x20           } else {\n\
             \x20               let raw14 = (((d2 as i32) << 7) | (d1 as i32)) - 8192;\n\
             \x20               (raw14 as f64) / 8192.0_f64\n\
             \x20           };\n\
             \x20           return;\n\
             \x20       }\n",
        );
    }
    if mu.uses_aftertouch {
        out.push_str(
            "        if st == 0xD0 {\n\
             \x20           self.fn_midi_aftertouch = if has_val { raw_val } else { (d1 as f64) / 127.0_f64 };\n\
             \x20           return;\n\
             \x20       }\n",
        );
    }
    if !mu.used_ccs.is_empty() || mu.uses_notes() {
        out.push_str("        if st == 0xB0 {\n");
        if !mu.used_ccs.is_empty() {
            out.push_str(
                "            if let Some(slot) = Self::fn_midi_cc_slot(d1) {\n\
                 \x20               self.fn_midi_cc[slot] = if has_val { raw_val } else { (d2 as f64) / 127.0_f64 };\n\
                 \x20           }\n",
            );
        }
        if mu.uses_notes() {
            out.push_str(
                "            if d1 == 120 || d1 == 123 {\n\
                 \x20               self.apply_fn_midi_panic();\n\
                 \x20           }\n",
            );
        }
        out.push_str("        }\n");
    }
    out.push_str("    }\n\n");

    // `flush_fn_midi_overflow`
    out.push_str("    fn flush_fn_midi_overflow(&mut self) {\n");
    if mu.uses_notes() {
        out.push_str(
            "        for word in 0..2usize {\n\
             \x20           let mut bits = self.fn_midi_overflow_rel[word];\n\
             \x20           while bits != 0 {\n\
             \x20               let tz = bits.trailing_zeros() as usize;\n\
             \x20               let pitch = ((word << 6) | tz) as u8;\n\
             \x20               self.apply_fn_midi_note_off(pitch);\n\
             \x20               bits &= bits - 1;\n\
             \x20           }\n\
             \x20       }\n\
             \x20       self.fn_midi_overflow_rel = [0; 2];\n\
             \x20       if self.fn_midi_overflow_panic {\n\
             \x20           self.apply_fn_midi_panic();\n\
             \x20           self.fn_midi_overflow_panic = false;\n\
             \x20       }\n",
        );
    }
    if !mu.used_ccs.is_empty() {
        let k = mu.used_ccs.len();
        let _ = write!(
            out,
            "        for slot in 0..{k} {{\n\
             \x20           if self.fn_midi_overflow_cc_has[slot] {{\n\
             \x20               self.fn_midi_cc[slot] = self.fn_midi_overflow_cc_val[slot];\n\
             \x20               self.fn_midi_overflow_cc_has[slot] = false;\n\
             \x20           }}\n\
             \x20       }}\n"
        );
    }
    out.push_str("    }\n\n");

    // `begin_fn_midi_block`
    out.push_str(
        "    fn begin_fn_midi_block(&mut self, samplesblock: usize) {\n\
         \x20       if !self.fn_midi_q_fresh {\n\
         \x20           self.clear_fn_midi_queue();\n\
         \x20       }\n\
         \x20       self.fn_midi_q_fresh = false;\n\
         \x20       let max_off = samplesblock.saturating_sub(1) as u32;\n\
         \x20       let n = self.fn_midi_q_len;\n\
         \x20       for i in 0..n {\n\
         \x20           if self.fn_midi_q_off[i] > max_off {\n\
         \x20               self.fn_midi_q_off[i] = max_off;\n\
         \x20           }\n\
         \x20       }\n\
         \x20       // Stable insertion sort by offset (preserves FIFO arrival order on ties).\n\
         \x20       for i in 1..n {\n\
         \x20           let ko = self.fn_midi_q_off[i];\n\
         \x20           let ks = self.fn_midi_q_st[i];\n\
         \x20           let kd1 = self.fn_midi_q_d1[i];\n\
         \x20           let kd2 = self.fn_midi_q_d2[i];\n\
         \x20           let kv = self.fn_midi_q_val[i];\n\
         \x20           let khv = self.fn_midi_q_has_val[i];\n\
         \x20           let mut j = i;\n\
         \x20           while j > 0 && self.fn_midi_q_off[j - 1] > ko {\n\
         \x20               self.fn_midi_q_off[j] = self.fn_midi_q_off[j - 1];\n\
         \x20               self.fn_midi_q_st[j] = self.fn_midi_q_st[j - 1];\n\
         \x20               self.fn_midi_q_d1[j] = self.fn_midi_q_d1[j - 1];\n\
         \x20               self.fn_midi_q_d2[j] = self.fn_midi_q_d2[j - 1];\n\
         \x20               self.fn_midi_q_val[j] = self.fn_midi_q_val[j - 1];\n\
         \x20               self.fn_midi_q_has_val[j] = self.fn_midi_q_has_val[j - 1];\n\
         \x20               j -= 1;\n\
         \x20           }\n\
         \x20           self.fn_midi_q_off[j] = ko;\n\
         \x20           self.fn_midi_q_st[j] = ks;\n\
         \x20           self.fn_midi_q_d1[j] = kd1;\n\
         \x20           self.fn_midi_q_d2[j] = kd2;\n\
         \x20           self.fn_midi_q_val[j] = kv;\n\
         \x20           self.fn_midi_q_has_val[j] = khv;\n\
         \x20       }\n\
         \x20       self.fn_midi_cursor = 0;\n\
         \x20       self.fn_midi_sample_pos = 0;\n\
         \x20       self.fn_midi_block_len = samplesblock as u32;\n\
         \x20       self.fn_midi_overflow_flushed = false;\n\
         \x20       if samplesblock == 0 {\n\
         \x20           while self.fn_midi_cursor < self.fn_midi_q_len {\n\
         \x20               let c = self.fn_midi_cursor;\n\
         \x20               let st = self.fn_midi_q_st[c];\n\
         \x20               let d1 = self.fn_midi_q_d1[c];\n\
         \x20               let d2 = self.fn_midi_q_d2[c];\n\
         \x20               let val = self.fn_midi_q_val[c];\n\
         \x20               let has_val = self.fn_midi_q_has_val[c];\n\
         \x20               self.fn_midi_cursor = c + 1;\n\
         \x20               self.apply_fn_midi_event(st, d1, d2, has_val, val);\n\
         \x20           }\n\
         \x20           self.flush_fn_midi_overflow();\n\
         \x20           self.fn_midi_overflow_flushed = true;\n\
         \x20       }\n\
         \x20   }\n\n",
    );

    // `advance_midi_sample`
    out.push_str("    #[inline]\n    fn advance_midi_sample(&mut self) {\n");
    if mu.uses_mono {
        out.push_str("        self.fn_midi_mono_trig = 0.0_f64;\n");
    }
    if mu.poly_voice_count > 0 {
        out.push_str("        self.fn_midi_v_trig.fill(0.0_f64);\n");
    }
    out.push_str(
        "        while self.fn_midi_cursor < self.fn_midi_q_len\n\
         \x20           && self.fn_midi_q_off[self.fn_midi_cursor] <= self.fn_midi_sample_pos\n\
         \x20       {\n\
         \x20           let c = self.fn_midi_cursor;\n\
         \x20           let st = self.fn_midi_q_st[c];\n\
         \x20           let d1 = self.fn_midi_q_d1[c];\n\
         \x20           let d2 = self.fn_midi_q_d2[c];\n\
         \x20           let val = self.fn_midi_q_val[c];\n\
         \x20           let has_val = self.fn_midi_q_has_val[c];\n\
         \x20           self.fn_midi_cursor = c + 1;\n\
         \x20           self.apply_fn_midi_event(st, d1, d2, has_val, val);\n\
         \x20       }\n\
         \x20       if !self.fn_midi_overflow_flushed\n\
         \x20           && self.fn_midi_cursor >= self.fn_midi_q_len\n\
         \x20           && self.fn_midi_sample_pos.saturating_add(1) >= self.fn_midi_block_len\n\
         \x20       {\n\
         \x20           self.flush_fn_midi_overflow();\n\
         \x20           self.fn_midi_overflow_flushed = true;\n\
         \x20       }\n\
         \x20       self.fn_midi_sample_pos = self.fn_midi_sample_pos.saturating_add(1);\n\
         \x20   }\n\n",
    );

    // `sync_fn_midi_only`: drain queued MIDI events into state without stepping audio DSP.
    out.push_str(
        "    fn sync_fn_midi_only(&mut self, samplesblock: usize) {\n\
         \x20       self.begin_fn_midi_block(samplesblock);\n\
         \x20       while self.fn_midi_cursor < self.fn_midi_q_len {\n\
         \x20           let c = self.fn_midi_cursor;\n\
         \x20           let st = self.fn_midi_q_st[c];\n\
         \x20           let d1 = self.fn_midi_q_d1[c];\n\
         \x20           let d2 = self.fn_midi_q_d2[c];\n\
         \x20           let val = self.fn_midi_q_val[c];\n\
         \x20           let has_val = self.fn_midi_q_has_val[c];\n\
         \x20           self.fn_midi_cursor = c + 1;\n\
         \x20           self.apply_fn_midi_event(st, d1, d2, has_val, val);\n\
         \x20       }\n\
         \x20       if !self.fn_midi_overflow_flushed {\n\
         \x20           self.flush_fn_midi_overflow();\n\
         \x20           self.fn_midi_overflow_flushed = true;\n\
         \x20       }\n",
    );
    if mu.uses_mono {
        out.push_str("        self.fn_midi_mono_trig = 0.0_f64;\n");
    }
    if mu.poly_voice_count > 0 {
        out.push_str("        self.fn_midi_v_trig.fill(0.0_f64);\n");
    }
    out.push_str(
        "        self.fn_midi_sample_pos = samplesblock as u32;\n\
         \x20   }\n\n",
    );
}

fn emit_rate_helpers(ctx: &EmitRustContext<'_>, layout: &StateLayout, out: &mut String) {
    let compiled = ctx.compiled;
    let graph = &compiled.graph;

    // `eval_init` (fills rdtable buffers FIRST if any Init node reads an RdTable, wait:
    // `rdtable` init_expr only uses TableIndex + Const + Config + srate, so filling tables first
    // guarantees any Init-rate RdTable lookup sees populated table entries!)
    out.push_str("    fn eval_init(&mut self) {\n");
    for (t_idx, td) in graph.tables.iter().enumerate() {
        let _ = writeln!(out, "        for __ti in 0..{}usize {{", td.size);
        let _ = writeln!(out, "            let __t_idx = __ti as f64;");
        let init_code = emit_table_init_expr(graph, td.init_expr, &mut HashMap::new());
        let _ = writeln!(out, "            self.tbl_{t_idx}[__ti] = {init_code};");
        out.push_str("        }\n");
    }
    for &sid in &compiled.init_order {
        let expr = emit_cached_or_leaf_expr(graph, sid, layout, None, false, None);
        let _ = writeln!(out, "        self.c_{} = {expr};", sid.0);
    }
    if let Some((lat_sid, _)) = graph.report.latency_samples {
        let expr = if layout.cached_nodes.contains(&lat_sid) {
            format!("self.c_{}", lat_sid.0)
        } else {
            emit_table_init_expr(graph, lat_sid, &mut HashMap::new())
        };
        let _ = writeln!(out, "        let __hr_lat = {expr};");
        out.push_str(
            "        self.pdc_delay = if __hr_lat.is_finite() && __hr_lat > 0.0_f64 { __hr_lat.round() } else { 0.0_f64 };\n",
        );
    }
    if let Some((tail_rep, _)) = graph.report.tail_samples {
        match tail_rep {
            TailReportIr::None => {
                out.push_str("        self.ext_tail_size = 0.0_f64;\n");
            }
            TailReportIr::Infinite => {
                out.push_str("        self.ext_tail_size = -1.0_f64;\n");
            }
            TailReportIr::Samples(tail_sid) => {
                let expr = if layout.cached_nodes.contains(&tail_sid) {
                    format!("self.c_{}", tail_sid.0)
                } else {
                    emit_table_init_expr(graph, tail_sid, &mut HashMap::new())
                };
                let _ = writeln!(out, "        let __hr_tail = {expr};");
                out.push_str(
                    "        self.ext_tail_size = if __hr_tail.is_finite() && __hr_tail > 0.0_f64 { __hr_tail.round() } else { 0.0_f64 };\n",
                );
            }
        }
    }
    out.push_str("    }\n\n");

    out.push_str("    fn eval_slider_only(&mut self) {\n");
    for &sid in &compiled.slider_only_order {
        let expr = emit_cached_or_leaf_expr(graph, sid, layout, None, false, None);
        let _ = writeln!(out, "        self.c_{} = {expr};", sid.0);
    }
    out.push_str("    }\n\n");

    out.push_str("    fn eval_transport_only(&mut self) {\n");
    for &sid in &compiled.transport_only_order {
        let expr = emit_cached_or_leaf_expr(graph, sid, layout, None, false, None);
        let _ = writeln!(out, "        self.c_{} = {expr};", sid.0);
    }
    out.push_str("    }\n\n");

    out.push_str("    fn eval_slider_and_transport(&mut self) {\n");
    for &sid in &compiled.slider_and_transport_order {
        let expr = emit_cached_or_leaf_expr(graph, sid, layout, None, false, None);
        let _ = writeln!(out, "        self.c_{} = {expr};", sid.0);
    }
    out.push_str("    }\n\n");
}

fn emit_table_init_expr(
    graph: &SignalGraph,
    id: SigId,
    memo: &mut HashMap<SigId, String>,
) -> String {
    if let Some(s) = memo.get(&id) {
        return s.clone();
    }
    let expr = match graph.node(id) {
        SigNode::Const(v) => f64_lit(*v),
        SigNode::TableIndex(_) => "__t_idx".to_string(),
        SigNode::Host(hv) => hv.rust_field().to_string(),
        SigNode::Unary(op, a) => {
            let ea = emit_table_init_expr(graph, *a, memo);
            emit_unary_rs(*op, &ea)
        }
        SigNode::Binary(op, a, b) => {
            let ea = emit_table_init_expr(graph, *a, memo);
            let eb = emit_table_init_expr(graph, *b, memo);
            emit_binary_rs(*op, &ea, &eb)
        }
        SigNode::Math1(f, a) => {
            let ea = emit_table_init_expr(graph, *a, memo);
            emit_math1_rs(*f, &ea, false)
        }
        SigNode::Math2(f, a, b) => {
            let ea = emit_table_init_expr(graph, *a, memo);
            let eb = emit_table_init_expr(graph, *b, memo);
            emit_math2_rs(*f, &ea, &eb)
        }
        SigNode::Select {
            cond,
            when_true,
            when_false,
        } => {
            let ec = emit_table_init_expr(graph, *cond, memo);
            let et = emit_table_init_expr(graph, *when_true, memo);
            let ef = emit_table_init_expr(graph, *when_false, memo);
            format!("(if gedk_truthy({ec}) {{ {et} }} else {{ {ef} }})")
        }
        _ => "0.0_f64".to_string(),
    };
    memo.insert(id, expr.clone());
    expr
}

fn operand_ref(
    graph: &SignalGraph,
    id: SigId,
    layout: &StateLayout,
    local_override: Option<&dyn Fn(SigId) -> Option<String>>,
) -> String {
    if let Some(f) = local_override
        && let Some(s) = f(id)
    {
        return s;
    }
    if layout.cached_nodes.contains(&id) {
        return format!("self.c_{}", id.0);
    }
    match graph.node(id) {
        SigNode::Const(v) => f64_lit(*v),
        SigNode::Slider(idx) => format!("self.sliders[{idx}]"),
        SigNode::Host(hv) => hv.rust_field().to_string(),
        SigNode::Midi(sig) => midi_signal_rust_field(*sig, &layout.midi_usage),
        SigNode::Input(ch) => format!("inputs.get({ch}).copied().unwrap_or(0.0_f64)"),
        SigNode::RecPrev { group, lane } => layout.rec_field(*group, *lane),
        _ => format!("v_{}", id.0),
    }
}

fn emit_cached_or_leaf_expr(
    graph: &SignalGraph,
    id: SigId,
    layout: &StateLayout,
    local_override: Option<&dyn Fn(SigId) -> Option<String>>,
    use_faithful_math: bool,
    fused_cmps: Option<&HashSet<SigId>>,
) -> String {
    let op_ref = |s: SigId| operand_ref(graph, s, layout, local_override);
    if let Some(fma) = layout.fma_plans.get(&id) {
        let ea = op_ref(fma.a);
        let eb = op_ref(fma.b);
        let ec = op_ref(fma.c);
        let fc = if fma.neg_c { format!("(-({ec}))") } else { ec };
        if fma.neg_a {
            if let SigNode::Const(va) = graph.node(fma.a) {
                return format!("gedk_fma::<HW_FMA>({}, {eb}, {fc})", f64_lit(-*va));
            }
            if let SigNode::Const(vb) = graph.node(fma.b) {
                return format!("gedk_fma::<HW_FMA>({ea}, {}, {fc})", f64_lit(-*vb));
            }
            return format!("gedk_fma::<HW_FMA>(-({ea}), {eb}, {fc})");
        }
        return format!("gedk_fma::<HW_FMA>({ea}, {eb}, {fc})");
    }
    match graph.node(id) {
        SigNode::Const(v) => f64_lit(*v),
        SigNode::Input(ch) => {
            if let Some(f) = local_override
                && let Some(s) = f(id)
            {
                s
            } else {
                format!("inputs.get({ch}).copied().unwrap_or(0.0_f64)")
            }
        }
        SigNode::Slider(idx) => format!("self.sliders[{idx}]"),
        SigNode::Host(hv) => hv.rust_field().to_string(),
        SigNode::Midi(sig) => {
            if let Some(f) = local_override
                && let Some(s) = f(id)
            {
                s
            } else {
                midi_signal_rust_field(*sig, &layout.midi_usage)
            }
        }
        SigNode::Unary(op, a) => emit_unary_rs(*op, &op_ref(*a)),
        SigNode::Binary(op, a, b) => match *op {
            BinaryOp::Div if layout.proven_nonzero.contains(b) => {
                format!("({} / {})", op_ref(*a), op_ref(*b))
            }
            BinaryOp::Pow if use_faithful_math => {
                if let SigNode::Const(base) = graph.node(*a)
                    && *base > 0.0
                    && base.is_finite()
                {
                    if base.to_bits() == 1.0_f64.to_bits() {
                        "1.0_f64".to_string()
                    } else {
                        format!(
                            "gedk_exp_faithful_f64::<HW_FMA>(({}) * {})",
                            op_ref(*b),
                            f64_lit(base.ln())
                        )
                    }
                } else {
                    emit_binary_rs(*op, &op_ref(*a), &op_ref(*b))
                }
            }
            _ => emit_binary_rs(*op, &op_ref(*a), &op_ref(*b)),
        },
        SigNode::Math1(f, a) => emit_math1_rs_checked(
            *f,
            &op_ref(*a),
            use_faithful_math,
            layout.proven_positive.contains(a),
            layout.proven_nonneg.contains(a),
        ),
        SigNode::Math2(f, a, b) => match *f {
            MathFn2::Pow if use_faithful_math => {
                if let SigNode::Const(base) = graph.node(*a)
                    && *base > 0.0
                    && base.is_finite()
                {
                    if base.to_bits() == 1.0_f64.to_bits() {
                        "1.0_f64".to_string()
                    } else {
                        format!(
                            "gedk_exp_faithful_f64::<HW_FMA>(({}) * {})",
                            op_ref(*b),
                            f64_lit(base.ln())
                        )
                    }
                } else {
                    emit_math2_rs(*f, &op_ref(*a), &op_ref(*b))
                }
            }
            _ => emit_math2_rs(*f, &op_ref(*a), &op_ref(*b)),
        },
        SigNode::Select {
            cond,
            when_true,
            when_false,
        } => {
            let et = op_ref(*when_true);
            let ef = op_ref(*when_false);
            if fused_cmps.is_some_and(|fc| fc.contains(cond))
                && let SigNode::Binary(op, cl, cr) = graph.node(*cond)
                && let Some(cmp) = cmp_op_rs(*op)
            {
                format!(
                    "(if {} {cmp} {} {{ {et} }} else {{ {ef} }})",
                    op_ref(*cl),
                    op_ref(*cr)
                )
            } else {
                let ec = op_ref(*cond);
                format!("(if gedk_truthy({ec}) {{ {et} }} else {{ {ef} }})")
            }
        }
        SigNode::RecPrev { group, lane } => layout.rec_field(*group, *lane),
        SigNode::RdTable { table, index, .. } => {
            let size = graph.tables[*table].size;
            let elide = layout.table_node_elide.get(&id).copied().unwrap_or(false);
            let ei = op_ref(*index);
            if elide {
                format!("self.tbl_{table}[f64::trunc({ei}) as usize]")
            } else {
                format!(
                    "self.tbl_{table}[gedk_sat_idx({ei}, {})]",
                    size.saturating_sub(1)
                )
            }
        }
        SigNode::AudioTable {
            asset,
            frame,
            channel,
            ..
        } => {
            let (frames, chs) = layout
                .audio_asset_dims
                .get(*asset)
                .copied()
                .unwrap_or((0, 0));
            if frames == 0 || chs == 0 {
                "0.0_f64".to_string()
            } else {
                let ef = op_ref(*frame);
                let ec = op_ref(*channel);
                format!(
                    "gedk_audio_read(GEDK_ASSET_{asset}, {frames}usize, {chs}usize, {ef}, {ec})"
                )
            }
        }
        SigNode::TableIndex(_) => "0.0_f64".to_string(),
        SigNode::Delay { .. } => unreachable!("Delay is emitted via emit_scalar_delay_stmt"),
    }
}

fn emit_scalar_delay_stmt(
    id: SigId,
    input_expr: &str,
    delay_expr: &str,
    dp: &DelayPlan,
    layout: &StateLayout,
    var_name: &str,
    indent: &str,
    out: &mut String,
) {
    if let Some((rg, lane)) = dp.shared_rec {
        let rf = layout.rec_field(rg, lane);
        let _ = writeln!(out, "{indent}let {var_name} = {rf};");
        return;
    }

    let is_soa = layout.delay_soa.get(&id).copied();
    let idx_expr = if dp.elide_saturation {
        format!("(f64::trunc({delay_expr}) as usize)")
    } else {
        format!("gedk_sat_idx({delay_expr}, {})", dp.max_delay)
    };

    match (dp.storage, is_soa) {
        (DelayStorage::Zero, _) => {
            let _ = writeln!(out, "{indent}let {var_name} = {input_expr};");
        }
        (DelayStorage::Scalar1, None) => {
            let nid = id.0;
            let _ = writeln!(out, "{indent}let __in_{nid} = {input_expr};");
            let _ = writeln!(out, "{indent}let __d_{nid} = {idx_expr};");
            let _ = writeln!(
                out,
                "{indent}let {var_name} = if __d_{nid} == 0 {{ __in_{nid} }} else {{ self.del_{nid} }};"
            );
            let _ = writeln!(out, "{indent}self.del_{nid} = __in_{nid};");
        }
        (DelayStorage::Scalar1, Some((g, d, l))) => {
            let nid = id.0;
            let _ = writeln!(out, "{indent}let __in_{nid} = {input_expr};");
            let _ = writeln!(out, "{indent}let __d_{nid} = {idx_expr};");
            let _ = writeln!(
                out,
                "{indent}let {var_name} = if __d_{nid} == 0 {{ __in_{nid} }} else {{ self.del_soa_{g}_{d}[{l}] }};"
            );
            let _ = writeln!(out, "{indent}self.del_soa_{g}_{d}[{l}] = __in_{nid};");
        }
        (DelayStorage::Scalar2, None) => {
            let nid = id.0;
            let _ = writeln!(out, "{indent}let __in_{nid} = {input_expr};");
            let _ = writeln!(out, "{indent}let __d_{nid} = {idx_expr};");
            let _ = writeln!(
                out,
                "{indent}let {var_name} = match __d_{nid} {{ 0 => __in_{nid}, 1 => self.del_{nid}_0, _ => self.del_{nid}_1 }};"
            );
            let _ = writeln!(out, "{indent}self.del_{nid}_1 = self.del_{nid}_0;");
            let _ = writeln!(out, "{indent}self.del_{nid}_0 = __in_{nid};");
        }
        (DelayStorage::Scalar2, Some((g, d, l))) => {
            let nid = id.0;
            let _ = writeln!(out, "{indent}let __in_{nid} = {input_expr};");
            let _ = writeln!(out, "{indent}let __d_{nid} = {idx_expr};");
            let _ = writeln!(
                out,
                "{indent}let {var_name} = match __d_{nid} {{ 0 => __in_{nid}, 1 => self.del_soa_{g}_{d}_0[{l}], _ => self.del_soa_{g}_{d}_1[{l}] }};"
            );
            let _ = writeln!(
                out,
                "{indent}self.del_soa_{g}_{d}_1[{l}] = self.del_soa_{g}_{d}_0[{l}];"
            );
            let _ = writeln!(out, "{indent}self.del_soa_{g}_{d}_0[{l}] = __in_{nid};");
        }
        (DelayStorage::ShiftArray(m), None) => {
            let nid = id.0;
            let _ = writeln!(out, "{indent}let __in_{nid} = {input_expr};");
            let _ = writeln!(out, "{indent}let __d_{nid} = {idx_expr};");
            let _ = writeln!(
                out,
                "{indent}let {var_name} = if __d_{nid} == 0 {{ __in_{nid} }} else {{ self.del_{nid}[__d_{nid} - 1] }};"
            );
            let _ = writeln!(
                out,
                "{indent}for __k in (1..{m}).rev() {{ self.del_{nid}[__k] = self.del_{nid}[__k - 1]; }}"
            );
            let _ = writeln!(out, "{indent}self.del_{nid}[0] = __in_{nid};");
        }
        (DelayStorage::ShiftArray(m), Some((g, d, l))) => {
            let nid = id.0;
            let _ = writeln!(out, "{indent}let __in_{nid} = {input_expr};");
            let _ = writeln!(out, "{indent}let __d_{nid} = {idx_expr};");
            let _ = writeln!(
                out,
                "{indent}let {var_name} = if __d_{nid} == 0 {{ __in_{nid} }} else {{ self.del_soa_{g}_{d}[__d_{nid} - 1][{l}] }};"
            );
            let _ = writeln!(
                out,
                "{indent}for __k in (1..{m}).rev() {{ self.del_soa_{g}_{d}[__k][{l}] = self.del_soa_{g}_{d}[__k - 1][{l}]; }}"
            );
            let _ = writeln!(out, "{indent}self.del_soa_{g}_{d}[0][{l}] = __in_{nid};");
        }
        (DelayStorage::RingBuffer { mask, .. }, None) => {
            let nid = id.0;
            let _ = writeln!(out, "{indent}let __in_{nid} = {input_expr};");
            let _ = writeln!(out, "{indent}let __d_{nid} = {idx_expr};");
            let _ = writeln!(out, "{indent}let __iota_{nid} = self.del_{nid}_iota;");
            let _ = writeln!(out, "{indent}self.del_{nid}[__iota_{nid}] = __in_{nid};");
            let _ = writeln!(
                out,
                "{indent}let {var_name} = self.del_{nid}[__iota_{nid}.wrapping_sub(__d_{nid}) & {mask}];"
            );
            let _ = writeln!(
                out,
                "{indent}self.del_{nid}_iota = (__iota_{nid} + 1) & {mask};"
            );
        }
        (DelayStorage::RingBuffer { mask, .. }, Some((g, d, l))) => {
            // Note: in `process_sample`, each lane visits this delay once; advance shared iota ONLY on the owner!
            let (owner_d, _, eff_mask) =
                layout.soa_ring_storage(g, d).unwrap_or((d, mask + 1, mask));
            let nid = id.0;
            let _ = writeln!(out, "{indent}let __in_{nid} = {input_expr};");
            let _ = writeln!(out, "{indent}let __d_{nid} = {idx_expr};");
            let _ = writeln!(
                out,
                "{indent}let __iota_{nid} = self.del_soa_{g}_{owner_d}_iota;"
            );
            let _ = writeln!(
                out,
                "{indent}self.del_soa_{g}_{owner_d}[{l}][__iota_{nid}] = __in_{nid};"
            );
            let _ = writeln!(
                out,
                "{indent}let {var_name} = self.del_soa_{g}_{owner_d}[{l}][__iota_{nid}.wrapping_sub(__d_{nid}) & {eff_mask}];"
            );
            // Shared iota advance is deferred until all lanes of this SoA delay have run at end of sample.
        }
    }
}

fn emit_process_sample(ctx: &EmitRustContext<'_>, layout: &StateLayout, out: &mut String) {
    let compiled = ctx.compiled;
    let graph = &compiled.graph;

    out.push_str("    #[inline]\n");
    out.push_str("    pub fn process_sample(&mut self, inputs: &[f64], outputs: &mut [f64]) {\n");
    out.push_str("        if !self.has_initialized {\n");
    out.push_str("            let sr = self.srate;\n");
    out.push_str("            self.init(sr);\n");
    out.push_str("        }\n");
    out.push_str("        if self.slider_dirty || self.transport_dirty {\n");
    out.push_str("            self.flush_dirty_block_rates();\n");
    out.push_str("        }\n");
    if !compiled.midi_usage.is_empty() {
        out.push_str("        self.advance_midi_sample();\n");
    }
    if layout.fast_math {
        out.push_str("        const HW_FMA: bool = cfg!(target_feature = \"fma\");\n");
    }

    // Snapshot all `RecPrev` values first (though DAG evaluation naturally reads `self.rec_*` before
    // end-of-sample writeback, keeping them read directly is clean and exact).
    for &sid in &compiled.sample_order {
        if layout.fma_consumed_muls.contains(&sid) {
            continue;
        }
        match graph.node(sid) {
            SigNode::Delay { input, delay, .. } => {
                let dp = &layout.delay_plans[&sid];
                let ei = operand_ref(graph, *input, layout, None);
                let ed = operand_ref(graph, *delay, layout, None);
                emit_scalar_delay_stmt(
                    sid,
                    &ei,
                    &ed,
                    dp,
                    layout,
                    &format!("v_{}", sid.0),
                    "        ",
                    out,
                );
            }
            _ => {
                let expr =
                    emit_cached_or_leaf_expr(graph, sid, layout, None, layout.fast_math, None);
                let _ = writeln!(out, "        let v_{} = {expr};", sid.0);
            }
        }
    }

    // Advance shared SoA ring-buffer iotas once per sample (after all lanes wrote/read at current iota).
    if let Some(cs) = &compiled.chunk_schedule {
        for (g_idx, grp) in cs.soa_groups.iter().enumerate() {
            for (d_idx, d_nodes) in grp.lane_delays.iter().enumerate() {
                if let DelayStorage::RingBuffer { .. } = layout.delay_plans[&d_nodes[0]].storage
                    && let Some((owner_d, _, eff_mask)) = layout.soa_ring_storage(g_idx, d_idx)
                    && owner_d == d_idx
                {
                    let _ = writeln!(
                        out,
                        "        self.del_soa_{g_idx}_{d_idx}_iota = (self.del_soa_{g_idx}_{d_idx}_iota + 1) & {eff_mask};"
                    );
                }
            }
        }
    }

    // Snapshot next feedback values, panel taps, and outputs BEFORE committing `self.rec_*`
    // so bare `RecPrev` outputs or taps observe the pre-update sample state.
    for rg in &graph.rec_groups {
        for (lane, &next_id) in rg.next.iter().enumerate() {
            let ev = operand_ref(graph, next_id, layout, None);
            let _ = writeln!(out, "        let __next_r_{}_{lane} = {ev};", rg.id.0);
        }
    }

    // Panel taps in deterministic order.
    for (t_idx, tap) in graph.taps.iter().enumerate() {
        emit_tap_stmt(ctx, layout, t_idx, tap, None, "        ", out);
    }

    // Audio outputs resolved against pre-update feedback state.
    for (ch, &out_id) in graph.outputs.iter().enumerate() {
        let ev = operand_ref(graph, out_id, layout, None);
        let _ = writeln!(out, "        let __out_{ch} = {ev};");
    }
    if let Some((gr_sid, _)) = graph.report.gain_reduction_db {
        let ev = operand_ref(graph, gr_sid, layout, None);
        let _ = writeln!(out, "        self.ext_gr_meter = {ev};");
    }

    // Simultaneous causal feedback state commit.
    for rg in &graph.rec_groups {
        for lane in 0..rg.width {
            let rf = layout.rec_field(rg.id, lane);
            let _ = writeln!(out, "        {rf} = __next_r_{}_{lane};", rg.id.0);
        }
    }

    for ch in 0..graph.outputs.len() {
        let _ = writeln!(
            out,
            "        if let Some(slot) = outputs.get_mut({ch}) {{ *slot = __out_{ch}; }}"
        );
    }

    out.push_str("    }\n\n");
}

fn emit_tap_stmt(
    ctx: &EmitRustContext<'_>,
    layout: &StateLayout,
    t_idx: usize,
    tap: &super::TapSink,
    local_override: Option<&dyn Fn(SigId) -> Option<String>>,
    indent: &str,
    out: &mut String,
) {
    let graph = &ctx.compiled.graph;
    match &tap.kind {
        TapKind::Meter {
            global_id, signal, ..
        } => {
            if let Some(&m_idx) = layout.meter_index_by_global.get(global_id) {
                let ev = operand_ref(graph, *signal, layout, local_override);
                let _ = writeln!(out, "{indent}self.meters[{m_idx}] = {ev};");
            }
        }
        TapKind::DisplayRing {
            buffer_id,
            length,
            signal,
            ..
        } => {
            if let Some(&d_idx) = layout.display_index_by_buffer.get(buffer_id)
                && *length > 0
            {
                let ev = operand_ref(graph, *signal, layout, local_override);
                let _ = writeln!(out, "{indent}{{");
                let _ = writeln!(out, "{indent}    let __p = self.disp_{d_idx}_pos;");
                let _ = writeln!(out, "{indent}    self.disp_{d_idx}[__p] = {ev};");
                let _ = writeln!(
                    out,
                    "{indent}    self.disp_{d_idx}_pos = if __p + 1 >= {length}usize {{ 0 }} else {{ __p + 1 }};"
                );
                let _ = writeln!(out, "{indent}}}");
            }
        }
        TapKind::DisplayIndexed {
            buffer_id,
            length,
            index,
            signal,
            ..
        } => {
            if let Some(&d_idx) = layout.display_index_by_buffer.get(buffer_id)
                && *length > 0
            {
                let ei = operand_ref(graph, *index, layout, local_override);
                let ev = operand_ref(graph, *signal, layout, local_override);
                if layout.tap_elide.get(t_idx).copied().unwrap_or(false) {
                    let _ = writeln!(
                        out,
                        "{indent}self.disp_{d_idx}[f64::trunc({ei}) as usize] = {ev};"
                    );
                } else {
                    let _ = writeln!(
                        out,
                        "{indent}if let Some(__ti) = gedk_tap_idx({ei}, {length}usize) {{ self.disp_{d_idx}[__ti] = {ev}; }}"
                    );
                }
            }
        }
        TapKind::DisplayFftMagnitude {
            buffer_id,
            size,
            hop,
            window,
            signal,
            smoothing,
            db,
            floor,
            ..
        } => {
            if let Some(&d_idx) = layout.display_index_by_buffer.get(buffer_id) {
                let ev = operand_ref(graph, *signal, layout, local_override);
                let es = operand_ref(graph, *smoothing, layout, local_override);
                let mask = *size - 1;
                let sum_w = window.sum(*size);
                let scale_dc = f64_lit(1.0_f64 / sum_w);
                let scale_ac = f64_lit(2.0_f64 / sum_w);
                let is_rect = *window == FftWindow::Rect;
                let floor_lit = f64_lit(*floor);
                let _ = writeln!(out, "{indent}{{");
                let _ = writeln!(
                    out,
                    "{indent}    self.fft_{t_idx}_ring[self.fft_{t_idx}_wpos] = {ev};"
                );
                let _ = writeln!(
                    out,
                    "{indent}    self.fft_{t_idx}_wpos = (self.fft_{t_idx}_wpos + 1) & {mask}usize;"
                );
                let _ = writeln!(out, "{indent}    self.fft_{t_idx}_cnt -= 1;");
                let _ = writeln!(out, "{indent}    if self.fft_{t_idx}_cnt == 0 {{");
                let _ = writeln!(out, "{indent}        self.fft_{t_idx}_cnt = {hop}usize;");
                let _ = writeln!(out, "{indent}        let __alpha = {es};");
                let _ = writeln!(out, "{indent}        gedk_fn_fft_magnitude(");
                let _ = writeln!(out, "{indent}            &self.fft_{t_idx}_ring,");
                let _ = writeln!(out, "{indent}            self.fft_{t_idx}_wpos,");
                let _ = writeln!(out, "{indent}            &self.fft_{t_idx}_win,");
                let _ = writeln!(out, "{indent}            &mut self.fft_{t_idx}_re,");
                let _ = writeln!(out, "{indent}            &mut self.fft_{t_idx}_im,");
                let _ = writeln!(out, "{indent}            &mut self.fft_{t_idx}_smooth,");
                let _ = writeln!(out, "{indent}            &mut self.disp_{d_idx},");
                let _ = writeln!(out, "{indent}            &mut self.fft_{t_idx}_seeded,");
                let _ = writeln!(out, "{indent}            __alpha,");
                let _ = writeln!(out, "{indent}            {scale_dc},");
                let _ = writeln!(out, "{indent}            {scale_ac},");
                let _ = writeln!(out, "{indent}            {is_rect},");
                let _ = writeln!(out, "{indent}            {db},");
                let _ = writeln!(out, "{indent}            {floor_lit},");
                let _ = writeln!(out, "{indent}        );");
                let _ = writeln!(out, "{indent}    }}");
                let _ = writeln!(out, "{indent}}}");
            }
        }
    }
}

fn emit_process_block(
    ctx: &EmitRustContext<'_>,
    layout: &StateLayout,
    out: &mut String,
    extra_fns: &mut String,
) {
    let compiled = ctx.compiled;

    out.push_str(
        "    pub fn process_block(&mut self, inputs: &[&[f64]], outputs: &mut [&mut [f64]], num_frames: usize) {\n\
         \x20       self.begin_block(num_frames);\n\
         \x20       self.process_block_without_begin(inputs, outputs, num_frames);\n\
         \x20   }\n\n\
         \x20   pub fn process_block_without_begin(&mut self, inputs: &[&[f64]], outputs: &mut [&mut [f64]], num_frames: usize) {\n\
         \x20       if num_frames == 0 { return; }\n",
    );

    let Some(cs) = &compiled.chunk_schedule else {
        // Scalar mode (`Unoptimized` or `NormalizedScalar`).
        let max_ch = ctx.num_inputs.max(ctx.num_outputs).max(1);
        let _ = writeln!(out, "        let mut in_frame = [0.0_f64; {max_ch}];");
        let _ = writeln!(out, "        let mut out_frame = [0.0_f64; {max_ch}];");
        if ctx.num_inputs <= 16 && ctx.num_outputs <= 16 {
            let _ = writeln!(
                out,
                "        if inputs.len() >= {} && outputs.len() >= {} {{",
                ctx.num_inputs, ctx.num_outputs
            );
            for c in 0..ctx.num_inputs {
                let _ = writeln!(out, "            let in_{c} = &inputs[{c}][..num_frames];");
            }
            if ctx.num_outputs > 0 {
                let mut pat = String::from("[");
                for c in 0..ctx.num_outputs {
                    if c > 0 {
                        pat.push_str(", ");
                    }
                    let _ = write!(pat, "out_{c}");
                }
                pat.push_str(", ..]");
                let _ = writeln!(
                    out,
                    "            let {pat} = outputs else {{ unreachable!() }};"
                );
                for c in 0..ctx.num_outputs {
                    let _ = writeln!(out, "            let out_{c} = &mut out_{c}[..num_frames];");
                }
            }
            out.push_str("            for i in 0..num_frames {\n");
            for c in 0..ctx.num_inputs {
                let _ = writeln!(out, "                in_frame[{c}] = in_{c}[i];");
            }
            let _ = writeln!(
                out,
                "                self.process_sample(&in_frame[..{}], &mut out_frame[..{}]);",
                ctx.num_inputs, ctx.num_outputs
            );
            for c in 0..ctx.num_outputs {
                let _ = writeln!(out, "                out_{c}[i] = out_frame[{c}];");
            }
            out.push_str("            }\n");
            out.push_str("            return;\n");
            out.push_str("        }\n");
        }
        let _ = writeln!(
            out,
            "        let n_in = inputs.len().min({});",
            ctx.num_inputs
        );
        let _ = writeln!(
            out,
            "        let n_out = outputs.len().min({});",
            ctx.num_outputs
        );
        out.push_str("        for i in 0..num_frames {\n");
        out.push_str("            for c in 0..n_in { in_frame[c] = inputs[c][i]; }\n");
        let _ = writeln!(
            out,
            "            for c in n_in..{} {{ in_frame[c] = 0.0_f64; }}",
            ctx.num_inputs
        );
        let _ = writeln!(
            out,
            "            self.process_sample(&in_frame[..{}], &mut out_frame[..{}]);",
            ctx.num_inputs, ctx.num_outputs
        );
        out.push_str("            for c in 0..n_out { outputs[c][i] = out_frame[c]; }\n");
        out.push_str("        }\n");
        out.push_str("    }\n\n");
        return;
    };

    let mut has_whole_block_fast_path = false;
    let mut use_direct_single_scc = false;
    if let Some(la) = &compiled.lookahead_1p {
        emit_lookahead_1p_block_fast_path(ctx, layout, la, out);
        has_whole_block_fast_path = true;
    } else if let Some(lbq) = &compiled.lookahead_bq {
        emit_lookahead_bq_block_fast_path(ctx, layout, lbq, out);
        has_whole_block_fast_path = true;
    } else if let Some(direct_lss) = DirectLssFastPath::try_build(ctx, layout, cs) {
        direct_lss.emit_helper_fn(extra_fns);
        direct_lss.emit_block_fast_path(&compiled.graph, layout, out);
        has_whole_block_fast_path = true;
    } else if let Some(direct_dd) = DirectDelayDecoupledSoaFastPath::try_build(ctx, layout, cs) {
        direct_dd.emit_helper_fn(ctx, layout, extra_fns);
        direct_dd.emit_block_fast_path(&compiled.graph, layout, out);
        has_whole_block_fast_path = true;
    } else if can_emit_direct_single_scc_fast_path(ctx, layout, cs) {
        use_direct_single_scc = true;
        has_whole_block_fast_path = true;
    }

    if use_direct_single_scc {
        if layout.fast_math {
            emit_x86_fma_method_dispatch("process_block_direct_scc_fast_impl", out);
            out.push_str(
                "    #[inline(always)]\n\
                 \x20   fn process_block_direct_scc_fast_impl<const HW_FMA: bool>(\n\
                 \x20       &mut self,\n\
                 \x20       inputs: &[&[f64]],\n\
                 \x20       outputs: &mut [&mut [f64]],\n\
                 \x20       num_frames: usize,\n\
                 \x20   ) {\n",
            );
            let _ = try_emit_direct_single_scc_fast_path(ctx, layout, cs, out);
            out.push_str(
                "        self.process_block_chunked_fallback(inputs, outputs, num_frames);\n\
                 \x20   }\n\n",
            );
        } else {
            let _ = try_emit_direct_single_scc_fast_path(ctx, layout, cs, out);
            out.push_str(
                "        self.process_block_chunked_fallback(inputs, outputs, num_frames);\n\
                 \x20   }\n\n",
            );
        }
    } else if has_whole_block_fast_path {
        out.push_str(
            "        self.process_block_chunked_fallback(inputs, outputs, num_frames);\n\
             \x20   }\n\n",
        );
    }

    if has_whole_block_fast_path {
        out.push_str(
            "    #[cold]\n\
             \x20   #[inline(never)]\n\
             \x20   fn process_block_chunked_fallback(\n\
             \x20       &mut self,\n\
             \x20       inputs: &[&[f64]],\n\
             \x20       outputs: &mut [&mut [f64]],\n\
             \x20       num_frames: usize,\n\
             \x20   ) {\n",
        );
    }

    if layout.fast_math {
        emit_x86_fma_method_dispatch("process_block_chunked_fast_impl", out);
        out.push_str(
            "    #[inline(always)]\n\
             \x20   fn process_block_chunked_fast_impl<const HW_FMA: bool>(\n\
             \x20       &mut self,\n\
             \x20       inputs: &[&[f64]],\n\
             \x20       outputs: &mut [&mut [f64]],\n\
             \x20       num_frames: usize,\n\
             \x20   ) {\n",
        );
        emit_chunked_process_block(ctx, layout, cs, out, extra_fns);
        out.push_str("    }\n\n");
    } else {
        emit_chunked_process_block(ctx, layout, cs, out, extra_fns);
        out.push_str("    }\n\n");
    }
}

fn emit_x86_fma_method_dispatch(impl_method: &str, out: &mut String) {
    let _ = write!(
        out,
        "        #[cfg(all(\n\
         \x20           target_arch = \"x86_64\",\n\
         \x20           target_feature = \"avx512f\",\n\
         \x20           target_feature = \"avx512vl\",\n\
         \x20           target_feature = \"fma\"\n\
         \x20       ))]\n\
         \x20       {{\n\
         \x20           self.{impl_method}::<true>(inputs, outputs, num_frames);\n\
         \x20           return;\n\
         \x20       }}\n\
         \x20       #[cfg(all(\n\
         \x20           target_arch = \"x86_64\",\n\
         \x20           not(all(\n\
         \x20               target_feature = \"avx512f\",\n\
         \x20               target_feature = \"avx512vl\",\n\
         \x20               target_feature = \"fma\"\n\
         \x20           ))\n\
         \x20       ))]\n\
         \x20       {{\n\
         \x20           #[target_feature(enable = \"avx512f,avx512vl,fma\")]\n\
         \x20           #[inline(never)]\n\
         \x20           unsafe fn run_avx512(\n\
         \x20               this: &mut Dsp,\n\
         \x20               inputs: &[&[f64]],\n\
         \x20               outputs: &mut [&mut [f64]],\n\
         \x20               num_frames: usize,\n\
         \x20           ) {{\n\
         \x20               this.{impl_method}::<true>(inputs, outputs, num_frames);\n\
         \x20           }}\n\
         \x20           #[target_feature(enable = \"avx2,fma\")]\n\
         \x20           #[inline(never)]\n\
         \x20           unsafe fn run_avx2(\n\
         \x20               this: &mut Dsp,\n\
         \x20               inputs: &[&[f64]],\n\
         \x20               outputs: &mut [&mut [f64]],\n\
         \x20               num_frames: usize,\n\
         \x20           ) {{\n\
         \x20               this.{impl_method}::<true>(inputs, outputs, num_frames);\n\
         \x20           }}\n\
         \x20           if std::is_x86_feature_detected!(\"avx512f\")\n\
         \x20               && std::is_x86_feature_detected!(\"avx512vl\")\n\
         \x20               && std::is_x86_feature_detected!(\"fma\")\n\
         \x20           {{\n\
         \x20               unsafe {{ run_avx512(self, inputs, outputs, num_frames) }};\n\
         \x20               return;\n\
         \x20           }}\n\
         \x20           if std::is_x86_feature_detected!(\"avx2\")\n\
         \x20               && std::is_x86_feature_detected!(\"fma\")\n\
         \x20           {{\n\
         \x20               unsafe {{ run_avx2(self, inputs, outputs, num_frames) }};\n\
         \x20               return;\n\
         \x20           }}\n\
         \x20       }}\n\
         \x20       #[cfg(not(all(\n\
         \x20           target_arch = \"x86_64\",\n\
         \x20           target_feature = \"avx512f\",\n\
         \x20           target_feature = \"avx512vl\",\n\
         \x20           target_feature = \"fma\"\n\
         \x20       )))]\n\
         \x20       {{\n\
         \x20           #[cfg(target_feature = \"fma\")]\n\
         \x20           {{\n\
         \x20               self.{impl_method}::<true>(inputs, outputs, num_frames);\n\
         \x20           }}\n\
         \x20           #[cfg(not(target_feature = \"fma\"))]\n\
         \x20           {{\n\
         \x20               self.{impl_method}::<false>(inputs, outputs, num_frames);\n\
         \x20           }}\n\
         \x20       }}\n\
         \x20   }}\n\n"
    );
}

fn emit_coeff_expr_rs(graph: &SignalGraph, layout: &StateLayout, expr: &CoeffExpr) -> String {
    match expr {
        CoeffExpr::Const(v) => f64_lit(*v),
        CoeffExpr::Node(sid) => operand_ref(graph, *sid, layout, None),
        CoeffExpr::Neg(a) => format!("(-({}))", emit_coeff_expr_rs(graph, layout, a)),
        CoeffExpr::Add(a, b) => format!(
            "({} + {})",
            emit_coeff_expr_rs(graph, layout, a),
            emit_coeff_expr_rs(graph, layout, b)
        ),
        CoeffExpr::Sub(a, b) => format!(
            "({} - {})",
            emit_coeff_expr_rs(graph, layout, a),
            emit_coeff_expr_rs(graph, layout, b)
        ),
        CoeffExpr::Mul(a, b) => format!(
            "({} * {})",
            emit_coeff_expr_rs(graph, layout, a),
            emit_coeff_expr_rs(graph, layout, b)
        ),
    }
}

fn emit_lookahead_1p_block_fast_path(
    ctx: &EmitRustContext<'_>,
    layout: &StateLayout,
    la: &Lookahead1pPlan,
    out: &mut String,
) {
    let graph = &ctx.compiled.graph;
    let req_in = la
        .channels
        .iter()
        .map(|c| c.input_ch + 1)
        .max()
        .unwrap_or(0);
    let req_out = la
        .channels
        .iter()
        .map(|c| c.output_ch + 1)
        .max()
        .unwrap_or(0);
    if req_out == 0 {
        return;
    }
    let _ = writeln!(
        out,
        "        if inputs.len() >= {req_in} && outputs.len() >= {req_out} {{"
    );
    let mut pat = String::from("[");
    for c in 0..req_out {
        if c > 0 {
            pat.push_str(", ");
        }
        let _ = write!(pat, "__la_out_{c}");
    }
    pat.push_str(", ..]");
    let _ = writeln!(
        out,
        "            let {pat} = outputs else {{ unreachable!() }};"
    );
    for (idx, ch) in la.channels.iter().enumerate() {
        let a_expr = emit_coeff_expr_rs(graph, layout, &ch.a_coeff);
        let b_expr = emit_coeff_expr_rs(graph, layout, &ch.b_coeff);
        let rf = layout.rec_field(ch.rec_group, 0);
        let _ = writeln!(out, "            let __la_a_{idx} = {a_expr};");
        let _ = writeln!(out, "            let __la_b_{idx} = {b_expr};");
        let _ = writeln!(
            out,
            "            {rf} = gedk_one_pole_la4_hs_f64(__la_a_{idx}, __la_b_{idx}, {rf}, &inputs[{}][..num_frames], &mut __la_out_{}[..num_frames]);",
            ch.input_ch, ch.output_ch
        );
        if let Some(ps) = &ch.post_scale {
            let ps_expr = emit_coeff_expr_rs(graph, layout, ps);
            let _ = writeln!(out, "            let __la_ps_{idx} = {ps_expr};");
            let _ = writeln!(
                out,
                "            for __y in &mut __la_out_{}[..num_frames] {{ *__y *= __la_ps_{idx}; }}",
                ch.output_ch
            );
        }
    }
    out.push_str("            return;\n");
    out.push_str("        }\n");
}

fn emit_lookahead_bq_block_fast_path(
    ctx: &EmitRustContext<'_>,
    layout: &StateLayout,
    lbq: &LookaheadBqPlan,
    out: &mut String,
) {
    let graph = &ctx.compiled.graph;
    let req_in = lbq
        .channels
        .iter()
        .map(|c| c.input_ch + 1)
        .max()
        .unwrap_or(0);
    let req_out = lbq
        .channels
        .iter()
        .flat_map(|c| match &c.output {
            LookaheadBqBlockOutput::Single {
                output_ch,
                dup_outputs,
                ..
            } => std::iter::once(*output_ch)
                .chain(dup_outputs.iter().copied())
                .collect::<Vec<_>>(),
            LookaheadBqBlockOutput::Dual {
                output_ch_a,
                dup_a,
                output_ch_b,
                dup_b,
                ..
            } => std::iter::once(*output_ch_a)
                .chain(dup_a.iter().copied())
                .chain(std::iter::once(*output_ch_b))
                .chain(dup_b.iter().copied())
                .collect::<Vec<_>>(),
        })
        .map(|ch| ch + 1)
        .max()
        .unwrap_or(0);
    if req_out == 0 {
        return;
    }
    let _ = writeln!(
        out,
        "        if inputs.len() >= {req_in} && outputs.len() >= {req_out} {{"
    );
    let mut pat = String::from("[");
    for c in 0..req_out {
        if c > 0 {
            pat.push_str(", ");
        }
        let _ = write!(pat, "__lbq_out_{c}");
    }
    pat.push_str(", ..]");
    let _ = writeln!(
        out,
        "            let {pat} = outputs else {{ unreachable!() }};"
    );
    for (idx, ch) in lbq.channels.iter().enumerate() {
        let m00 = emit_coeff_expr_rs(graph, layout, &ch.m[0][0]);
        let m01 = emit_coeff_expr_rs(graph, layout, &ch.m[0][1]);
        let m10 = emit_coeff_expr_rs(graph, layout, &ch.m[1][0]);
        let m11 = emit_coeff_expr_rs(graph, layout, &ch.m[1][1]);
        let g0 = emit_coeff_expr_rs(graph, layout, &ch.g[0]);
        let g1 = emit_coeff_expr_rs(graph, layout, &ch.g[1]);
        let rf0 = layout.rec_field(ch.rec_group, ch.state_lanes[0]);
        let rf1 = layout.rec_field(ch.rec_group, ch.state_lanes[1]);
        let _ = writeln!(out, "            let mut __lbq_st_{idx} = [{rf0}, {rf1}];");
        match &ch.output {
            LookaheadBqBlockOutput::Single {
                output_ch,
                dup_outputs,
                form,
            } => {
                let c0 = emit_coeff_expr_rs(graph, layout, &form.c0);
                let c1 = emit_coeff_expr_rs(graph, layout, &form.c1);
                let d = emit_coeff_expr_rs(graph, layout, &form.d);
                let _ = writeln!(
                    out,
                    "            let __lbq_c_{idx} = gedk_biquad_ss_la4_coeffs({m00}, {m01}, {m10}, {m11}, {g0}, {g1}, {c0}, {c1}, {d});"
                );
                let _ = writeln!(
                    out,
                    "            gedk_biquad_ss_la4_f64(&__lbq_c_{idx}, &mut __lbq_st_{idx}, &inputs[{}][..num_frames], &mut __lbq_out_{output_ch}[..num_frames]);",
                    ch.input_ch
                );
                for &dup in dup_outputs {
                    let _ = writeln!(
                        out,
                        "            __lbq_out_{dup}[..num_frames].copy_from_slice(&__lbq_out_{output_ch}[..num_frames]);"
                    );
                }
            }
            LookaheadBqBlockOutput::Dual {
                output_ch_a,
                dup_a,
                form_a,
                output_ch_b,
                dup_b,
                form_b,
            } => {
                let ca0 = emit_coeff_expr_rs(graph, layout, &form_a.c0);
                let ca1 = emit_coeff_expr_rs(graph, layout, &form_a.c1);
                let da = emit_coeff_expr_rs(graph, layout, &form_a.d);
                let cb0 = emit_coeff_expr_rs(graph, layout, &form_b.c0);
                let cb1 = emit_coeff_expr_rs(graph, layout, &form_b.c1);
                let db = emit_coeff_expr_rs(graph, layout, &form_b.d);
                let _ = writeln!(
                    out,
                    "            let __lbq_c_{idx} = gedk_biquad_ss_la4_2out_coeffs({m00}, {m01}, {m10}, {m11}, {g0}, {g1}, {ca0}, {ca1}, {da}, {cb0}, {cb1}, {db});"
                );
                let _ = writeln!(
                    out,
                    "            gedk_biquad_ss_la4_2out_f64(&__lbq_c_{idx}, &mut __lbq_st_{idx}, &inputs[{}][..num_frames], &mut __lbq_out_{output_ch_a}[..num_frames], &mut __lbq_out_{output_ch_b}[..num_frames]);",
                    ch.input_ch
                );
                for &dup in dup_a {
                    let _ = writeln!(
                        out,
                        "            __lbq_out_{dup}[..num_frames].copy_from_slice(&__lbq_out_{output_ch_a}[..num_frames]);"
                    );
                }
                for &dup in dup_b {
                    let _ = writeln!(
                        out,
                        "            __lbq_out_{dup}[..num_frames].copy_from_slice(&__lbq_out_{output_ch_b}[..num_frames]);"
                    );
                }
            }
        }
        let _ = writeln!(out, "            {rf0} = __lbq_st_{idx}[0];");
        let _ = writeln!(out, "            {rf1} = __lbq_st_{idx}[1];");
    }
    out.push_str("            return;\n");
    out.push_str("        }\n");
}

fn visit_node_operands(node: &SigNode, mut f: impl FnMut(SigId)) {
    match node {
        SigNode::Unary(_, a) | SigNode::Math1(_, a) | SigNode::RdTable { index: a, .. } => f(*a),
        SigNode::Binary(_, a, b)
        | SigNode::Math2(_, a, b)
        | SigNode::Delay {
            input: a, delay: b, ..
        }
        | SigNode::AudioTable {
            frame: a,
            channel: b,
            ..
        } => {
            f(*a);
            f(*b);
        }
        SigNode::Select {
            cond,
            when_true,
            when_false,
        } => {
            f(*cond);
            f(*when_true);
            f(*when_false);
        }
        _ => {}
    }
}

fn collect_stage_fused_cmps(
    graph: &SignalGraph,
    layout: &StateLayout,
    nodes: &[SigId],
    rec_groups: &[RecGroupId],
) -> HashSet<SigId> {
    let stage_set: HashSet<SigId> = nodes.iter().copied().collect();
    let mut use_count: HashMap<SigId, usize> = HashMap::new();
    for &sid in nodes {
        if layout.fma_consumed_muls.contains(&sid) {
            continue;
        }
        if let Some(fma) = layout.fma_plans.get(&sid) {
            *use_count.entry(fma.a).or_insert(0) += 1;
            *use_count.entry(fma.b).or_insert(0) += 1;
            *use_count.entry(fma.c).or_insert(0) += 1;
        } else {
            visit_node_operands(graph.node(sid), |op| {
                *use_count.entry(op).or_insert(0) += 1;
            });
        }
    }
    let mut rec_nexts: HashSet<SigId> = HashSet::new();
    for &rg_id in rec_groups {
        for &next_id in &graph.rec_groups[rg_id.0].next {
            rec_nexts.insert(next_id);
        }
    }
    let mut fused = HashSet::new();
    for &sid in nodes {
        if let SigNode::Select { cond, .. } = graph.node(sid)
            && stage_set.contains(cond)
            && !layout.scratch_index.contains_key(cond)
            && !rec_nexts.contains(cond)
            && use_count.get(cond).copied().unwrap_or(0) == 1
            && let SigNode::Binary(op, _, _) = graph.node(*cond)
            && cmp_op_rs(*op).is_some()
        {
            fused.insert(*cond);
        }
    }
    fused
}

fn collect_stage_hoisted_invs(
    graph: &SignalGraph,
    layout: &StateLayout,
    nodes: &[SigId],
    rec_groups: &[RecGroupId],
) -> (Vec<usize>, Vec<SigId>) {
    let mut sliders = HashSet::new();
    let mut cached = HashSet::new();
    let mut record = |op: SigId| {
        if layout.cached_nodes.contains(&op) {
            cached.insert(op);
        } else if let SigNode::Slider(idx) = graph.node(op) {
            sliders.insert(*idx);
        }
    };
    for &sid in nodes {
        if layout.fma_consumed_muls.contains(&sid) {
            continue;
        }
        if let Some(fma) = layout.fma_plans.get(&sid) {
            record(fma.a);
            record(fma.b);
            record(fma.c);
        } else {
            visit_node_operands(graph.node(sid), &mut record);
        }
    }
    for &rg_id in rec_groups {
        for &next_id in &graph.rec_groups[rg_id.0].next {
            record(next_id);
        }
    }
    let mut s_vec: Vec<usize> = sliders.into_iter().collect();
    s_vec.sort_unstable();
    let mut c_vec: Vec<SigId> = cached.into_iter().collect();
    c_vec.sort_unstable();
    (s_vec, c_vec)
}

fn emit_x86_fma_dispatch_fn(
    fn_name: &str,
    impl_name: &str,
    params: &[String],
    arg_names: &[String],
    out: &mut String,
) {
    let param_str = params.join(", ");
    let arg_str = arg_names.join(", ");
    out.push_str("#[inline(never)]\n#[allow(clippy::too_many_arguments)]\n");
    let _ = writeln!(out, "fn {fn_name}({param_str}) {{");
    let _ = writeln!(
        out,
        "    #[cfg(all(\n\
         \x20       target_arch = \"x86_64\",\n\
         \x20       target_feature = \"avx512f\",\n\
         \x20       target_feature = \"avx512vl\",\n\
         \x20       target_feature = \"fma\"\n\
         \x20   ))]\n\
         \x20   {{\n\
         \x20       {impl_name}::<true>({arg_str});\n\
         \x20       return;\n\
         \x20   }}\n\
         \x20   #[cfg(all(\n\
         \x20       target_arch = \"x86_64\",\n\
         \x20       not(all(\n\
         \x20           target_feature = \"avx512f\",\n\
         \x20           target_feature = \"avx512vl\",\n\
         \x20           target_feature = \"fma\"\n\
         \x20       ))\n\
         \x20   ))]\n\
         \x20   {{\n\
         \x20       #[target_feature(enable = \"avx512f,avx512vl,fma\")]\n\
         \x20       #[inline(never)]\n\
         \x20       #[allow(clippy::too_many_arguments)]\n\
         \x20       unsafe fn run_avx512({param_str}) {{\n\
         \x20           {impl_name}::<true>({arg_str});\n\
         \x20       }}\n\
         \x20       #[target_feature(enable = \"avx2,fma\")]\n\
         \x20       #[inline(never)]\n\
         \x20       #[allow(clippy::too_many_arguments)]\n\
         \x20       unsafe fn run_avx2({param_str}) {{\n\
         \x20           {impl_name}::<true>({arg_str});\n\
         \x20       }}\n\
         \x20       if std::is_x86_feature_detected!(\"avx512f\")\n\
         \x20           && std::is_x86_feature_detected!(\"avx512vl\")\n\
         \x20           && std::is_x86_feature_detected!(\"fma\")\n\
         \x20       {{\n\
         \x20           unsafe {{ run_avx512({arg_str}) }};\n\
         \x20           return;\n\
         \x20       }}\n\
         \x20       if std::is_x86_feature_detected!(\"avx2\")\n\
         \x20           && std::is_x86_feature_detected!(\"fma\")\n\
         \x20       {{\n\
         \x20           unsafe {{ run_avx2({arg_str}) }};\n\
         \x20           return;\n\
         \x20       }}\n\
         \x20   }}\n\
         \x20   #[cfg(not(all(\n\
         \x20       target_arch = \"x86_64\",\n\
         \x20       target_feature = \"avx512f\",\n\
         \x20       target_feature = \"avx512vl\",\n\
         \x20       target_feature = \"fma\"\n\
         \x20   )))]\n\
         \x20   {{\n\
         \x20       #[cfg(target_feature = \"fma\")]\n\
         \x20       {{\n\
         \x20           {impl_name}::<true>({arg_str});\n\
         \x20       }}\n\
         \x20       #[cfg(not(target_feature = \"fma\"))]\n\
         \x20       {{\n\
         \x20           {impl_name}::<false>({arg_str});\n\
         \x20       }}\n\
         \x20   }}\n\
         }}\n"
    );
}

fn is_cheap_direct_scc_node(node: &SigNode) -> bool {
    match node {
        SigNode::Math1(f, _) => !matches!(
            f,
            MathFn1::Sin
                | MathFn1::Cos
                | MathFn1::Tan
                | MathFn1::Asin
                | MathFn1::Acos
                | MathFn1::Atan
                | MathFn1::Exp
                | MathFn1::Log
                | MathFn1::Log10
                | MathFn1::Log2
                | MathFn1::Sqrt
                | MathFn1::InvSqrt
        ),
        SigNode::Binary(BinaryOp::Pow, _, _)
        | SigNode::Math2(MathFn2::Pow | MathFn2::Atan2, _, _)
        | SigNode::RdTable { .. }
        | SigNode::AudioTable { .. } => false,
        _ => true,
    }
}

fn can_emit_direct_single_scc_fast_path(
    ctx: &EmitRustContext<'_>,
    _layout: &StateLayout,
    cs: &ChunkSchedule,
) -> bool {
    let compiled = ctx.compiled;
    let graph = &compiled.graph;
    if !compiled.midi_usage.is_empty()
        || !graph.taps.is_empty()
        || graph.report.gain_reduction_db.is_some()
        || ctx.num_inputs > 16
        || ctx.num_outputs > 16
        || graph.outputs.len() != ctx.num_outputs
    {
        return false;
    }
    let mut scc_count = 0usize;
    let mut stateless_count = 0usize;
    for stage in &cs.stages {
        match stage {
            LoopStage::RecursiveScc { .. } => {
                scc_count += 1;
            }
            LoopStage::StatelessChunk { nodes } => {
                stateless_count += nodes.len();
                if nodes
                    .iter()
                    .any(|&sid| !is_cheap_direct_scc_node(graph.node(sid)))
                {
                    return false;
                }
            }
            _ => return false,
        }
    }
    scc_count == 1 && stateless_count <= 32
}

/// Pass F1: Direct whole-block single-SCC fusion (`0 ULP` bit-exact!).
/// When a graph has no MIDI/Taps/GR-meter, exactly one `RecursiveScc`, zero `SoaLanes`/Lookahead
/// stages, and only small transcendental-free surrounding `StatelessChunk`s (e.g. FDN reverbs),
/// fuses the entire `sample_order` into one register-hoisted `0..num_frames` loop with zero chunk
/// scratch buffers, zero stack copies, and zero per-chunk struct reloads/stores.
fn try_emit_direct_single_scc_fast_path(
    ctx: &EmitRustContext<'_>,
    layout: &StateLayout,
    cs: &ChunkSchedule,
    out: &mut String,
) -> bool {
    if !can_emit_direct_single_scc_fast_path(ctx, layout, cs) {
        return false;
    }
    let compiled = ctx.compiled;
    let graph = &compiled.graph;
    let mut all_recs: Vec<RecGroupId> = Vec::new();
    for stage in &cs.stages {
        if let LoopStage::RecursiveScc { rec_groups, .. } = stage {
            all_recs.extend(rec_groups.iter().copied());
        }
    }

    let nodes = &compiled.sample_order;
    let stage_set: HashSet<SigId> = nodes.iter().copied().collect();
    let rec_set: HashSet<RecGroupId> = all_recs.iter().copied().collect();
    let fused_cmps = collect_stage_fused_cmps(graph, layout, nodes, &all_recs);
    let (hoisted_sliders, hoisted_cached) =
        collect_stage_hoisted_invs(graph, layout, nodes, &all_recs);
    let hs_set: HashSet<usize> = hoisted_sliders.iter().copied().collect();
    let hc_set: HashSet<SigId> = hoisted_cached.iter().copied().collect();

    let mut hoisted_rings: Vec<(SigId, usize, usize)> = Vec::new();
    for &sid in nodes {
        if matches!(graph.node(sid), SigNode::Delay { .. })
            && !layout.delay_soa.contains_key(&sid)
            && let Some(dp) = layout.delay_plans.get(&sid)
            && dp.shared_rec.is_none()
            && let DelayStorage::RingBuffer { cap, mask } = dp.storage
        {
            hoisted_rings.push((sid, cap, mask));
        }
    }
    let hoisted_ring_set: HashSet<SigId> = hoisted_rings.iter().map(|&(sid, _, _)| sid).collect();

    let mut ring_cap_groups: Vec<(usize, usize, Vec<SigId>)> = Vec::new();
    let mut ring_cap_map: HashMap<usize, usize> = HashMap::new();
    for &(sid, cap, mask) in &hoisted_rings {
        if let Some(&g) = ring_cap_map.get(&cap) {
            ring_cap_groups[g].2.push(sid);
        } else {
            let g = ring_cap_groups.len();
            ring_cap_map.insert(cap, g);
            ring_cap_groups.push((cap, mask, vec![sid]));
        }
    }

    let pre_lookup = |sid: SigId| -> Option<String> {
        if hc_set.contains(&sid) {
            return Some(format!("__hc_{}", sid.0));
        }
        if let SigNode::Slider(idx) = graph.node(sid)
            && hs_set.contains(idx)
        {
            return Some(format!("__hs_{idx}"));
        }
        None
    };
    let mut hoisted_ring_const_d: HashMap<SigId, usize> = HashMap::new();
    let mut hoisted_ring_inv_d: HashMap<SigId, String> = HashMap::new();
    for &(sid, _, _) in &hoisted_rings {
        if let SigNode::Delay { delay, .. } = graph.node(sid) {
            let dp = &layout.delay_plans[&sid];
            if let SigNode::Const(v) = graph.node(*delay) {
                let d_usize = if dp.elide_saturation {
                    v.trunc() as usize
                } else if !v.is_finite() || *v <= 0.0 {
                    0
                } else {
                    (v.trunc() as usize).min(dp.max_delay)
                };
                hoisted_ring_const_d.insert(sid, d_usize);
            } else if compiled.rates[delay.0] != Rate::Sample {
                let ed = operand_ref(graph, *delay, layout, Some(&pre_lookup));
                let idx_expr = if dp.elide_saturation {
                    format!("(f64::trunc({ed}) as usize)")
                } else {
                    format!("gedk_sat_idx({ed}, {})", dp.max_delay)
                };
                hoisted_ring_inv_d.insert(sid, idx_expr);
            }
        }
    }

    let _ = writeln!(
        out,
        "        if inputs.len() >= {} && outputs.len() >= {} {{",
        ctx.num_inputs, ctx.num_outputs
    );
    for c in 0..ctx.num_inputs {
        let _ = writeln!(out, "            let in_{c} = &inputs[{c}][..num_frames];");
    }
    if ctx.num_outputs > 0 {
        let mut pat = String::from("[");
        for c in 0..ctx.num_outputs {
            if c > 0 {
                pat.push_str(", ");
            }
            let _ = write!(pat, "out_{c}");
        }
        pat.push_str(", ..]");
        let _ = writeln!(
            out,
            "            let {pat} = outputs else {{ unreachable!() }};"
        );
        for c in 0..ctx.num_outputs {
            let _ = writeln!(out, "            let out_{c} = &mut out_{c}[..num_frames];");
        }
    }
    for &idx in &hoisted_sliders {
        let _ = writeln!(out, "            let __hs_{idx} = self.sliders[{idx}];");
    }
    for &cid in &hoisted_cached {
        let _ = writeln!(out, "            let __hc_{} = self.c_{};", cid.0, cid.0);
    }
    for &rg_id in &all_recs {
        let rg = &graph.rec_groups[rg_id.0];
        for lane in 0..rg.width {
            let rf = layout.rec_field(rg_id, lane);
            let _ = writeln!(out, "            let mut __hr_{}_{lane} = {rf};", rg_id.0);
        }
    }
    for &(sid, cap, _) in &hoisted_rings {
        let nid = sid.0;
        if layout.inline_rings.contains(&sid) {
            let padded = cap + 2;
            let _ = writeln!(
                out,
                "            let __db_{nid}: &mut [f64; {padded}] = &mut self.del_{nid};"
            );
        } else {
            let _ = writeln!(
                out,
                "            let __db_{nid}: &mut [f64] = &mut self.del_{nid}[..{cap}];"
            );
        }
        if let Some(expr) = hoisted_ring_inv_d.get(&sid) {
            let _ = writeln!(out, "            let __hd_{nid}: usize = {expr};");
        }
    }
    for (cg, &(_, mask, ref sids)) in ring_cap_groups.iter().enumerate() {
        let first_nid = sids[0].0;
        let _ = writeln!(
            out,
            "            let mut __hi_g{cg}: usize = self.del_{first_nid}_iota & {mask};"
        );
    }

    // Pass F3: Contiguous Delay-Cut Direct Single-SCC (`0 ULP` bit-exact, proved by
    // `//gedk_faust_opt` `delay_cut_recurrence_equiv`).
    // When all delays are constant-offset hoisted rings with `4 <= d < cap`, split `0..num_frames`
    // into non-wrapping contiguous sub-blocks `m <= min(64, min_d)`:
    // - Phase 1 (immutable unit-stride `&__db[rpos..rpos+m]`): 8-wide AVX-512 pre-recurrence &
    //   output mix (zero `vgatherqpd`, zero `& mask`, zero shift-array copies via `t=0` + `1..m`).
    // - Phase 2 (mutable unit-stride `&mut __db[wpos..wpos+m]`): lean core recurrence (e.g. 4x
    //   AVX2 1-pole dampers) + unit-stride ring writes.
    let mut emitted_delay_cut = false;
    if !hoisted_rings.is_empty()
        && hoisted_rings.iter().all(|&(sid, cap, _)| {
            hoisted_ring_const_d
                .get(&sid)
                .is_some_and(|&d| d >= 4 && d < cap)
        })
        && nodes.iter().all(|&sid| {
            !matches!(graph.node(sid), SigNode::Delay { .. }) || hoisted_ring_set.contains(&sid)
        })
    {
        let min_d = hoisted_rings
            .iter()
            .map(|&(sid, _, _)| hoisted_ring_const_d[&sid])
            .min()
            .unwrap();
        let max_m = min_d.min(64);
        let mut delay_fed_recs: HashMap<(RecGroupId, usize), SigId> = HashMap::new();
        let mut core_recs: Vec<(RecGroupId, usize, SigId)> = Vec::new();
        for &rg_id in &all_recs {
            let rg = &graph.rec_groups[rg_id.0];
            for (lane, &next_id) in rg.next.iter().enumerate() {
                if hoisted_ring_set.contains(&next_id) {
                    delay_fed_recs.insert((rg_id, lane), next_id);
                } else {
                    core_recs.push((rg_id, lane, next_id));
                }
            }
        }
        if !delay_fed_recs.is_empty() && !core_recs.is_empty() {
            let mut dep_core: HashMap<SigId, bool> = HashMap::new();
            for &sid in nodes {
                if layout.fma_consumed_muls.contains(&sid) || fused_cmps.contains(&sid) {
                    continue;
                }
                let is_core = match graph.node(sid) {
                    SigNode::Delay { .. } => false,
                    SigNode::RecPrev { group, lane } if rec_set.contains(group) => {
                        !delay_fed_recs.contains_key(&(*group, *lane))
                    }
                    _ => {
                        let mut d = false;
                        let mut chk = |op: SigId| {
                            if dep_core.get(&op).copied().unwrap_or(false) {
                                d = true;
                            }
                        };
                        if let Some(fma) = layout.fma_plans.get(&sid) {
                            chk(fma.a);
                            chk(fma.b);
                            chk(fma.c);
                        } else if let SigNode::Select {
                            cond,
                            when_true,
                            when_false,
                        } = graph.node(sid)
                        {
                            chk(*when_true);
                            chk(*when_false);
                            if fused_cmps.contains(cond)
                                && let SigNode::Binary(_, ca, cb) = graph.node(*cond)
                            {
                                chk(*ca);
                                chk(*cb);
                            } else {
                                chk(*cond);
                            }
                        } else {
                            visit_node_operands(graph.node(sid), chk);
                        }
                        d
                    }
                };
                dep_core.insert(sid, is_core);
            }

            let mut phase1_nodes: Vec<SigId> = Vec::new();
            let mut phase2_nodes: Vec<SigId> = Vec::new();
            for &sid in nodes {
                if layout.fma_consumed_muls.contains(&sid) || fused_cmps.contains(&sid) {
                    continue;
                }
                if dep_core.get(&sid).copied().unwrap_or(false) {
                    phase2_nodes.push(sid);
                } else {
                    phase1_nodes.push(sid);
                }
            }
            let phase1_set: HashSet<SigId> = phase1_nodes.iter().copied().collect();

            let mut p1_buf_set: HashSet<SigId> = HashSet::new();
            let mut mark_p1_buf = |op: SigId| {
                if phase1_set.contains(&op)
                    && !matches!(
                        graph.node(op),
                        SigNode::Input(_)
                            | SigNode::Const(_)
                            | SigNode::Slider(_)
                            | SigNode::Host(_)
                    )
                    && !hc_set.contains(&op)
                {
                    p1_buf_set.insert(op);
                }
            };
            for &sid in &phase2_nodes {
                if let Some(fma) = layout.fma_plans.get(&sid) {
                    mark_p1_buf(fma.a);
                    mark_p1_buf(fma.b);
                    mark_p1_buf(fma.c);
                } else if let SigNode::Select {
                    cond,
                    when_true,
                    when_false,
                } = graph.node(sid)
                {
                    mark_p1_buf(*when_true);
                    mark_p1_buf(*when_false);
                    if fused_cmps.contains(cond)
                        && let SigNode::Binary(_, ca, cb) = graph.node(*cond)
                    {
                        mark_p1_buf(*ca);
                        mark_p1_buf(*cb);
                    } else {
                        mark_p1_buf(*cond);
                    }
                } else {
                    visit_node_operands(graph.node(sid), &mut mark_p1_buf);
                }
            }
            for &(sid, _, _) in &hoisted_rings {
                if let SigNode::Delay { input, .. } = graph.node(sid) {
                    mark_p1_buf(*input);
                }
            }
            for &(_, _, next_id) in &core_recs {
                mark_p1_buf(next_id);
            }

            if p1_buf_set.len() <= 16 {
                let mut p1_buf_sorted: Vec<SigId> = p1_buf_set.iter().copied().collect();
                p1_buf_sorted.sort_unstable();
                let mut p1_outs: Vec<(usize, SigId)> = Vec::new();
                let mut p2_outs: Vec<(usize, SigId)> = Vec::new();
                for (ch, &out_id) in graph.outputs.iter().enumerate() {
                    if dep_core.get(&out_id).copied().unwrap_or(false) {
                        p2_outs.push((ch, out_id));
                    } else {
                        p1_outs.push((ch, out_id));
                    }
                }
                let mut df_sorted: Vec<(RecGroupId, usize, SigId)> = delay_fed_recs
                    .iter()
                    .map(|(&(rg, lane), &rsid)| (rg, lane, rsid))
                    .collect();
                df_sorted.sort_unstable_by_key(|&(rg, lane, _)| (rg.0, lane));

                for &sid in &p1_buf_sorted {
                    let _ = writeln!(
                        out,
                        "            let mut __p1_{} = [0.0_f64; {max_m}];",
                        sid.0
                    );
                }
                out.push_str("            let mut __pos = 0usize;\n");
                out.push_str("            while __pos < num_frames {\n");
                out.push_str("                let __rem = num_frames - __pos;\n");
                for (cg, &(cap, _, _)) in ring_cap_groups.iter().enumerate() {
                    let _ = writeln!(out, "                let __wav_{cg} = {cap} - __hi_g{cg};");
                }
                for &(sid, cap, mask) in &hoisted_rings {
                    let nid = sid.0;
                    let cg = ring_cap_map[&cap];
                    let d_lit = hoisted_ring_const_d[&sid];
                    let _ = writeln!(
                        out,
                        "                let __rpos_{nid} = __hi_g{cg}.wrapping_sub({d_lit}usize) & {mask};"
                    );
                    let _ = writeln!(
                        out,
                        "                let __rav_{nid} = {cap} - __rpos_{nid};"
                    );
                }
                let mut m_expr = format!("__rem.min({max_m})");
                for cg in 0..ring_cap_groups.len() {
                    let _ = write!(m_expr, ".min(__wav_{cg})");
                }
                for &(sid, _, _) in &hoisted_rings {
                    let _ = write!(m_expr, ".min(__rav_{})", sid.0);
                }
                let _ = writeln!(out, "                let __m = {m_expr};");
                out.push_str("                let __m1 = __m - 1;\n");

                // Phase 1: Immutable unit-stride ring reads + pre-recurrence + Phase-1 outputs.
                out.push_str("                {\n");
                for &(sid, _, _) in &hoisted_rings {
                    let nid = sid.0;
                    let _ = writeln!(
                        out,
                        "                    let __dr_{nid}: &[f64] = &__db_{nid}[__rpos_{nid}..__rpos_{nid} + __m];"
                    );
                }
                // `t = 0` scalar prologue (avoids any shift-array copy for `delay_fed_recs`).
                out.push_str("                    {\n");
                let lookup_t0 = |sid: SigId| -> Option<String> {
                    if let SigNode::Input(ch) = graph.node(sid) {
                        return Some(format!("in_{ch}[__pos]"));
                    }
                    if hoisted_ring_set.contains(&sid) {
                        return Some(format!("__dr_{}[0]", sid.0));
                    }
                    if let SigNode::RecPrev { group, lane } = graph.node(sid)
                        && delay_fed_recs.contains_key(&(*group, *lane))
                    {
                        return Some(format!("__hr_{}_{lane}", group.0));
                    }
                    if phase1_set.contains(&sid) {
                        return Some(format!("v_{}", sid.0));
                    }
                    if hc_set.contains(&sid) {
                        return Some(format!("__hc_{}", sid.0));
                    }
                    if let SigNode::Slider(idx) = graph.node(sid)
                        && hs_set.contains(idx)
                    {
                        return Some(format!("__hs_{idx}"));
                    }
                    None
                };
                for &sid in &phase1_nodes {
                    match graph.node(sid) {
                        SigNode::Input(_)
                        | SigNode::Const(_)
                        | SigNode::Slider(_)
                        | SigNode::Host(_) => {}
                        SigNode::Delay { .. } => {
                            if p1_buf_set.contains(&sid) {
                                let _ = writeln!(
                                    out,
                                    "                        __p1_{}[0] = __dr_{}[0];",
                                    sid.0, sid.0
                                );
                            }
                        }
                        SigNode::RecPrev { group, lane }
                            if delay_fed_recs.contains_key(&(*group, *lane)) =>
                        {
                            if p1_buf_set.contains(&sid) {
                                let _ = writeln!(
                                    out,
                                    "                        __p1_{}[0] = __hr_{}_{lane};",
                                    sid.0, group.0
                                );
                            }
                        }
                        _ => {
                            let expr = emit_cached_or_leaf_expr(
                                graph,
                                sid,
                                layout,
                                Some(&lookup_t0),
                                layout.fast_math,
                                Some(&fused_cmps),
                            );
                            let _ = writeln!(out, "                        let v_{} = {expr};", sid.0);
                            if p1_buf_set.contains(&sid) {
                                let _ = writeln!(
                                    out,
                                    "                        __p1_{}[0] = v_{};",
                                    sid.0, sid.0
                                );
                            }
                        }
                    }
                }
                for &(ch, out_id) in &p1_outs {
                    let ev = operand_ref(graph, out_id, layout, Some(&lookup_t0));
                    let _ = writeln!(out, "                        out_{ch}[__pos] = {ev};");
                }
                out.push_str("                    }\n");

                // `t = 1..__m` pure unit-stride 8-wide AVX-512 loop (`0..__m1`).
                out.push_str("                    if __m1 > 0 {\n");
                for c in 0..ctx.num_inputs {
                    let _ = writeln!(
                        out,
                        "                        let __p1_in_{c}: &[f64] = &in_{c}[__pos + 1..__pos + __m];"
                    );
                }
                for &(ch, _) in &p1_outs {
                    let _ = writeln!(
                        out,
                        "                        let __p1_out_{ch}: &mut [f64] = &mut out_{ch}[__pos + 1..__pos + __m];"
                    );
                }
                for &(sid, _, _) in &hoisted_rings {
                    let nid = sid.0;
                    let _ = writeln!(
                        out,
                        "                        let __dr_prev_{nid}: &[f64] = &__dr_{nid}[..__m1];"
                    );
                    let _ = writeln!(
                        out,
                        "                        let __dr_cur_{nid}: &[f64] = &__dr_{nid}[1..__m];"
                    );
                }
                for &sid in &p1_buf_sorted {
                    let nid = sid.0;
                    let _ = writeln!(
                        out,
                        "                        let __p1_w_{nid}: &mut [f64] = &mut __p1_{nid}[1..__m];"
                    );
                }
                let lookup_tvec = |sid: SigId| -> Option<String> {
                    if let SigNode::Input(ch) = graph.node(sid) {
                        return Some(format!("__p1_in_{ch}[t]"));
                    }
                    if hoisted_ring_set.contains(&sid) {
                        return Some(format!("__dr_cur_{}[t]", sid.0));
                    }
                    if let SigNode::RecPrev { group, lane } = graph.node(sid)
                        && let Some(&ring_sid) = delay_fed_recs.get(&(*group, *lane))
                    {
                        return Some(format!("__dr_prev_{}[t]", ring_sid.0));
                    }
                    if phase1_set.contains(&sid) {
                        return Some(format!("v_{}", sid.0));
                    }
                    if hc_set.contains(&sid) {
                        return Some(format!("__hc_{}", sid.0));
                    }
                    if let SigNode::Slider(idx) = graph.node(sid)
                        && hs_set.contains(idx)
                    {
                        return Some(format!("__hs_{idx}"));
                    }
                    None
                };
                out.push_str("                        for t in 0..__m1 {\n");
                for &sid in &phase1_nodes {
                    match graph.node(sid) {
                        SigNode::Input(_)
                        | SigNode::Const(_)
                        | SigNode::Slider(_)
                        | SigNode::Host(_) => {}
                        SigNode::Delay { .. } => {
                            if p1_buf_set.contains(&sid) {
                                let _ = writeln!(
                                    out,
                                    "                            __p1_w_{}[t] = __dr_cur_{}[t];",
                                    sid.0, sid.0
                                );
                            }
                        }
                        SigNode::RecPrev { group, lane }
                            if delay_fed_recs.contains_key(&(*group, *lane)) =>
                        {
                            if p1_buf_set.contains(&sid) {
                                let ring_sid = delay_fed_recs[&(*group, *lane)];
                                let _ = writeln!(
                                    out,
                                    "                            __p1_w_{}[t] = __dr_prev_{}[t];",
                                    sid.0, ring_sid.0
                                );
                            }
                        }
                        _ => {
                            let expr = emit_cached_or_leaf_expr(
                                graph,
                                sid,
                                layout,
                                Some(&lookup_tvec),
                                layout.fast_math,
                                Some(&fused_cmps),
                            );
                            let _ = writeln!(
                                out,
                                "                            let v_{} = {expr};",
                                sid.0
                            );
                            if p1_buf_set.contains(&sid) {
                                let _ = writeln!(
                                    out,
                                    "                            __p1_w_{}[t] = v_{};",
                                    sid.0, sid.0
                                );
                            }
                        }
                    }
                }
                for &(ch, out_id) in &p1_outs {
                    let ev = operand_ref(graph, out_id, layout, Some(&lookup_tvec));
                    let _ = writeln!(out, "                            __p1_out_{ch}[t] = {ev};");
                }
                out.push_str("                        }\n");
                out.push_str("                    }\n");
                for &(rg_id, lane, ring_sid) in &df_sorted {
                    let _ = writeln!(
                        out,
                        "                    __hr_{}_{lane} = __dr_{}[__m - 1];",
                        rg_id.0, ring_sid.0
                    );
                }
                out.push_str("                }\n");

                // Phase 2: Lean core recurrence + direct mutable unit-stride ring writes.
                out.push_str("                {\n");
                for c in 0..ctx.num_inputs {
                    let _ = writeln!(
                        out,
                        "                    let __p2_in_{c}: &[f64] = &in_{c}[__pos..__pos + __m];"
                    );
                }
                for &(ch, _) in &p2_outs {
                    let _ = writeln!(
                        out,
                        "                    let __p2_out_{ch}: &mut [f64] = &mut out_{ch}[__pos..__pos + __m];"
                    );
                }
                for &sid in &p1_buf_sorted {
                    let nid = sid.0;
                    let _ = writeln!(
                        out,
                        "                    let __p1_r_{nid}: &[f64] = &__p1_{nid}[..__m];"
                    );
                }
                for &(sid, cap, _) in &hoisted_rings {
                    let nid = sid.0;
                    let cg = ring_cap_map[&cap];
                    let _ = writeln!(
                        out,
                        "                    let __dw_{nid}: &mut [f64] = &mut __db_{nid}[__hi_g{cg}..__hi_g{cg} + __m];"
                    );
                }
                let phase2_set: HashSet<SigId> = phase2_nodes.iter().copied().collect();
                let lookup_p2 = |sid: SigId| -> Option<String> {
                    if let SigNode::Input(ch) = graph.node(sid) {
                        return Some(format!("__p2_in_{ch}[t]"));
                    }
                    if let SigNode::RecPrev { group, lane } = graph.node(sid)
                        && rec_set.contains(group)
                        && !delay_fed_recs.contains_key(&(*group, *lane))
                    {
                        return Some(format!("__hr_{}_{lane}", group.0));
                    }
                    if p1_buf_set.contains(&sid) {
                        return Some(format!("__p1_r_{}[t]", sid.0));
                    }
                    if phase2_set.contains(&sid) {
                        return Some(format!("v_{}", sid.0));
                    }
                    if hc_set.contains(&sid) {
                        return Some(format!("__hc_{}", sid.0));
                    }
                    if let SigNode::Slider(idx) = graph.node(sid)
                        && hs_set.contains(idx)
                    {
                        return Some(format!("__hs_{idx}"));
                    }
                    None
                };
                out.push_str("                    for t in 0..__m {\n");
                for &sid in &phase2_nodes {
                    if let SigNode::RecPrev { group, lane } = graph.node(sid)
                        && rec_set.contains(group)
                    {
                        let _ = writeln!(
                            out,
                            "                        let v_{} = __hr_{}_{lane};",
                            sid.0, group.0
                        );
                        continue;
                    }
                    let expr = emit_cached_or_leaf_expr(
                        graph,
                        sid,
                        layout,
                        Some(&lookup_p2),
                        layout.fast_math,
                        Some(&fused_cmps),
                    );
                    let _ = writeln!(out, "                        let v_{} = {expr};", sid.0);
                }
                for &(sid, _, _) in &hoisted_rings {
                    let SigNode::Delay { input, .. } = graph.node(sid) else {
                        unreachable!();
                    };
                    let ei = operand_ref(graph, *input, layout, Some(&lookup_p2));
                    let _ = writeln!(out, "                        __dw_{}[t] = {ei};", sid.0);
                }
                for &(ch, out_id) in &p2_outs {
                    let ev = operand_ref(graph, out_id, layout, Some(&lookup_p2));
                    let _ = writeln!(out, "                        __p2_out_{ch}[t] = {ev};");
                }
                for &(rg_id, lane, next_id) in &core_recs {
                    let ev = operand_ref(graph, next_id, layout, Some(&lookup_p2));
                    let _ = writeln!(
                        out,
                        "                        let __nr_{}_{lane} = {ev};",
                        rg_id.0
                    );
                }
                for &(rg_id, lane, _) in &core_recs {
                    let _ = writeln!(
                        out,
                        "                        __hr_{}_{lane} = __nr_{}_{lane};",
                        rg_id.0, rg_id.0
                    );
                }
                out.push_str("                    }\n");
                out.push_str("                }\n");

                for (cg, &(_, mask, _)) in ring_cap_groups.iter().enumerate() {
                    let _ = writeln!(
                        out,
                        "                __hi_g{cg} = (__hi_g{cg} + __m) & {mask};"
                    );
                }
                out.push_str("                __pos += __m;\n");
                out.push_str("            }\n");
                emitted_delay_cut = true;
            }
        }
    }

    if !emitted_delay_cut {
    let lookup = |sid: SigId| -> Option<String> {
        if let SigNode::Input(ch) = graph.node(sid) {
            return Some(format!("in_{ch}[i]"));
        }
        if let SigNode::RecPrev { group, lane } = graph.node(sid)
            && rec_set.contains(group)
        {
            return Some(format!("__hr_{}_{lane}", group.0));
        }
        if stage_set.contains(&sid) {
            return Some(format!("v_{}", sid.0));
        }
        if hc_set.contains(&sid) {
            return Some(format!("__hc_{}", sid.0));
        }
        if let SigNode::Slider(idx) = graph.node(sid)
            && hs_set.contains(idx)
        {
            return Some(format!("__hs_{idx}"));
        }
        None
    };

    out.push_str("            for i in 0..num_frames {\n");
    for &sid in nodes {
        if layout.fma_consumed_muls.contains(&sid) || fused_cmps.contains(&sid) {
            continue;
        }
        match graph.node(sid) {
            SigNode::Delay { input, delay, .. } => {
                let dp = &layout.delay_plans[&sid];
                let ei = operand_ref(graph, *input, layout, Some(&lookup));
                let ed = operand_ref(graph, *delay, layout, Some(&lookup));
                if let Some((rg, lane)) = dp.shared_rec
                    && rec_set.contains(&rg)
                {
                    let _ = writeln!(
                        out,
                        "                let v_{} = __hr_{}_{lane};",
                        sid.0, rg.0
                    );
                } else if hoisted_ring_set.contains(&sid) {
                    let DelayStorage::RingBuffer { cap, mask } = dp.storage else {
                        unreachable!();
                    };
                    let cg = ring_cap_map[&cap];
                    let nid = sid.0;
                    let _ = writeln!(out, "                let __in_{nid} = {ei};");
                    let _ = writeln!(out, "                __db_{nid}[__hi_g{cg}] = __in_{nid};");
                    if let Some(&d_lit) = hoisted_ring_const_d.get(&sid) {
                        let _ = writeln!(
                            out,
                            "                let v_{nid} = __db_{nid}[__hi_g{cg}.wrapping_sub({d_lit}usize) & {mask}];"
                        );
                    } else if hoisted_ring_inv_d.contains_key(&sid) {
                        let _ = writeln!(
                            out,
                            "                let v_{nid} = __db_{nid}[__hi_g{cg}.wrapping_sub(__hd_{nid}) & {mask}];"
                        );
                    } else {
                        let idx_expr = if dp.elide_saturation {
                            format!("(f64::trunc({ed}) as usize)")
                        } else {
                            format!("gedk_sat_idx({ed}, {})", dp.max_delay)
                        };
                        let _ = writeln!(out, "                let __d_{nid} = {idx_expr};");
                        let _ = writeln!(
                            out,
                            "                let v_{nid} = __db_{nid}[__hi_g{cg}.wrapping_sub(__d_{nid}) & {mask}];"
                        );
                    }
                } else {
                    emit_scalar_delay_stmt(
                        sid,
                        &ei,
                        &ed,
                        dp,
                        layout,
                        &format!("v_{}", sid.0),
                        "                ",
                        out,
                    );
                }
            }
            SigNode::RecPrev { group, lane } if rec_set.contains(group) => {
                let _ = writeln!(
                    out,
                    "                let v_{} = __hr_{}_{lane};",
                    sid.0, group.0
                );
            }
            _ => {
                let expr = emit_cached_or_leaf_expr(
                    graph,
                    sid,
                    layout,
                    Some(&lookup),
                    layout.fast_math,
                    Some(&fused_cmps),
                );
                let _ = writeln!(out, "                let v_{} = {expr};", sid.0);
            }
        }
    }
    for (ch, &out_id) in graph.outputs.iter().enumerate() {
        let ev = operand_ref(graph, out_id, layout, Some(&lookup));
        let _ = writeln!(out, "                out_{ch}[i] = {ev};");
    }
    for (cg, &(_, mask, _)) in ring_cap_groups.iter().enumerate() {
        let _ = writeln!(
            out,
            "                __hi_g{cg} = (__hi_g{cg} + 1) & {mask};"
        );
    }
    for &rg_id in &all_recs {
        let rg = &graph.rec_groups[rg_id.0];
        for (lane, &next_id) in rg.next.iter().enumerate() {
            let ev = operand_ref(graph, next_id, layout, Some(&lookup));
            let _ = writeln!(out, "                let __nr_{}_{lane} = {ev};", rg_id.0);
        }
    }
    for &rg_id in &all_recs {
        let rg = &graph.rec_groups[rg_id.0];
        for lane in 0..rg.width {
            let _ = writeln!(
                out,
                "                __hr_{}_{lane} = __nr_{}_{lane};",
                rg_id.0, rg_id.0
            );
        }
    }
    out.push_str("            }\n");
    }
    for &rg_id in &all_recs {
        let rg = &graph.rec_groups[rg_id.0];
        for lane in 0..rg.width {
            let rf = layout.rec_field(rg_id, lane);
            let _ = writeln!(out, "            {rf} = __hr_{}_{lane};", rg_id.0);
        }
    }
    for (cg, &(_, _, ref sids)) in ring_cap_groups.iter().enumerate() {
        for &sid in sids {
            let nid = sid.0;
            let _ = writeln!(out, "            self.del_{nid}_iota = __hi_g{cg};");
        }
    }
    out.push_str("            return;\n");
    out.push_str("        }\n");
    true
}

fn emit_chunked_process_block(
    ctx: &EmitRustContext<'_>,
    layout: &StateLayout,
    cs: &ChunkSchedule,
    out: &mut String,
    extra_fns: &mut String,
) {
    let graph = &ctx.compiled.graph;

    // Pre-plan all SoA stages first so we know if any stage is delay-decoupled (allowing wider
    // `CHUNK = 512` to eliminate per-32-sample function-call & `d_off` overhead when stack fits!).
    let mut soa_plans: Vec<SoaStagePlan> = Vec::new();
    for stage in &cs.stages {
        if let LoopStage::SoaLanes { group, .. } = stage {
            let g_idx = soa_plans.len();
            soa_plans.push(SoaStagePlan::build(ctx, layout, g_idx, group));
        }
    }
    let mu = &ctx.compiled.midi_usage;
    let has_recursive_scc = cs
        .stages
        .iter()
        .any(|s| matches!(s, LoopStage::RecursiveScc { .. }));
    let has_delay_decoupled_soa = soa_plans
        .iter()
        .any(|p| p.can_delay_decouple_time_vec(graph, layout));
    let chunk = if cs.scratch_on_stack
        && mu.is_empty()
        && !has_recursive_scc
        && has_delay_decoupled_soa
        && cs.scratch_nodes.len() <= 4
    {
        cs.chunk_size.max(64)
    } else {
        cs.chunk_size
    };

    let _ = writeln!(out, "        const CHUNK: usize = {chunk};");
    if cs.scratch_on_stack {
        for idx in 0..cs.scratch_nodes.len() {
            let _ = writeln!(out, "        let mut sc_{idx} = [0.0_f64; CHUNK];");
        }
        for idx in 0..mu.distinct_signals.len() {
            let _ = writeln!(out, "        let mut midi_stg_{idx} = [0.0_f64; CHUNK];");
        }
    }
    let _ = writeln!(
        out,
        "        static ZERO_CHUNK: [f64; CHUNK] = [0.0_f64; CHUNK];"
    );

    // Emit SoA prologues/helpers & hoist Lookahead1p/Bq coefficients/state ONCE before `while base < num_frames`.
    let mut soa_emit_idx = 0usize;
    for (s_idx, stage) in cs.stages.iter().enumerate() {
        match stage {
            LoopStage::SoaLanes { .. } => {
                let plan = &soa_plans[soa_emit_idx];
                soa_emit_idx += 1;
                plan.emit_block_prologue(graph, layout, out);
                plan.emit_helper_fn(ctx, layout, extra_fns);
            }
            LoopStage::Lookahead1p { channels } => {
                for (c_idx, ch) in channels.iter().enumerate() {
                    let a_expr = emit_coeff_expr_rs(graph, layout, &ch.a_coeff);
                    let b_expr = emit_coeff_expr_rs(graph, layout, &ch.b_coeff);
                    let rf = layout.rec_field(ch.rec_group, 0);
                    let _ = writeln!(out, "        let __la_s{s_idx}_{c_idx}_a = {a_expr};");
                    let _ = writeln!(out, "        let __la_s{s_idx}_{c_idx}_b = {b_expr};");
                    let _ = writeln!(out, "        let mut __la_s{s_idx}_{c_idx}_r = {rf};");
                }
            }
            LoopStage::LookaheadBq { channels } => {
                for (c_idx, ch) in channels.iter().enumerate() {
                    let m00 = emit_coeff_expr_rs(graph, layout, &ch.m[0][0]);
                    let m01 = emit_coeff_expr_rs(graph, layout, &ch.m[0][1]);
                    let m10 = emit_coeff_expr_rs(graph, layout, &ch.m[1][0]);
                    let m11 = emit_coeff_expr_rs(graph, layout, &ch.m[1][1]);
                    let g0 = emit_coeff_expr_rs(graph, layout, &ch.g[0]);
                    let g1 = emit_coeff_expr_rs(graph, layout, &ch.g[1]);
                    let rf0 = layout.rec_field(ch.rec_group, ch.state_lanes[0]);
                    let rf1 = layout.rec_field(ch.rec_group, ch.state_lanes[1]);
                    match &ch.output {
                        LookaheadBqStageOutput::Single { form, .. } => {
                            let c0 = emit_coeff_expr_rs(graph, layout, &form.c0);
                            let c1 = emit_coeff_expr_rs(graph, layout, &form.c1);
                            let d = emit_coeff_expr_rs(graph, layout, &form.d);
                            let _ = writeln!(
                                out,
                                "        let __lbq_s{s_idx}_{c_idx}_c = gedk_biquad_ss_la4_coeffs({m00}, {m01}, {m10}, {m11}, {g0}, {g1}, {c0}, {c1}, {d});"
                            );
                        }
                        LookaheadBqStageOutput::Dual { form_a, form_b, .. } => {
                            let ca0 = emit_coeff_expr_rs(graph, layout, &form_a.c0);
                            let ca1 = emit_coeff_expr_rs(graph, layout, &form_a.c1);
                            let da = emit_coeff_expr_rs(graph, layout, &form_a.d);
                            let cb0 = emit_coeff_expr_rs(graph, layout, &form_b.c0);
                            let cb1 = emit_coeff_expr_rs(graph, layout, &form_b.c1);
                            let db = emit_coeff_expr_rs(graph, layout, &form_b.d);
                            let _ = writeln!(
                                out,
                                "        let __lbq_s{s_idx}_{c_idx}_c = gedk_biquad_ss_la4_2out_coeffs({m00}, {m01}, {m10}, {m11}, {g0}, {g1}, {ca0}, {ca1}, {da}, {cb0}, {cb1}, {db});"
                            );
                        }
                    }
                    let _ = writeln!(
                        out,
                        "        let mut __lbq_s{s_idx}_{c_idx}_st = [{rf0}, {rf1}];"
                    );
                }
            }
            _ => {}
        }
    }

    // Identify scratch nodes that are written by a stage and ONLY read once as a final audio output
    // channel (never consumed by any other stage, tap, or gain_reduction_db), so stages can write
    // directly into `outputs[ch][base..base + len]` with zero trailing `copy_from_slice`.
    let mut consumed_scratches: HashSet<SigId> = HashSet::new();
    let mut soa_scan_idx = 0usize;
    for stage in &cs.stages {
        match stage {
            LoopStage::StatelessChunk { nodes } => {
                let st_set: HashSet<SigId> = nodes.iter().copied().collect();
                for &sid in nodes {
                    visit_node_operands(graph.node(sid), |op| {
                        if !st_set.contains(&op) && layout.scratch_index.contains_key(&op) {
                            consumed_scratches.insert(op);
                        }
                    });
                }
            }
            LoopStage::RecursiveScc { nodes, rec_groups } => {
                let st_set: HashSet<SigId> = nodes.iter().copied().collect();
                for &sid in nodes {
                    visit_node_operands(graph.node(sid), |op| {
                        if !st_set.contains(&op) && layout.scratch_index.contains_key(&op) {
                            consumed_scratches.insert(op);
                        }
                    });
                }
                for &rg_id in rec_groups {
                    for &next_id in &graph.rec_groups[rg_id.0].next {
                        if !st_set.contains(&next_id) && layout.scratch_index.contains_key(&next_id)
                        {
                            consumed_scratches.insert(next_id);
                        }
                    }
                }
            }
            LoopStage::SoaLanes { .. } => {
                for src in &soa_plans[soa_scan_idx].in_slices {
                    if let SoaSampleSrc::Scratch(sc_i) = *src {
                        consumed_scratches.insert(cs.scratch_nodes[sc_i]);
                    }
                }
                soa_scan_idx += 1;
            }
            LoopStage::Lookahead1p { channels } => {
                for ch in channels {
                    if layout.scratch_index.contains_key(&ch.src_node) {
                        consumed_scratches.insert(ch.src_node);
                    }
                }
            }
            LoopStage::LookaheadBq { channels } => {
                for ch in channels {
                    if layout.scratch_index.contains_key(&ch.src_node) {
                        consumed_scratches.insert(ch.src_node);
                    }
                }
            }
            LoopStage::Taps { tap_indices } => {
                for &t_idx in tap_indices {
                    match &graph.taps[t_idx].kind {
                        TapKind::Meter { signal, .. }
                        | TapKind::DisplayRing { signal, .. }
                        | TapKind::DisplayFftMagnitude { signal, .. } => {
                            if layout.scratch_index.contains_key(signal) {
                                consumed_scratches.insert(*signal);
                            }
                        }
                        TapKind::DisplayIndexed { index, signal, .. } => {
                            if layout.scratch_index.contains_key(index) {
                                consumed_scratches.insert(*index);
                            }
                            if layout.scratch_index.contains_key(signal) {
                                consumed_scratches.insert(*signal);
                            }
                        }
                    }
                }
            }
        }
    }
    if let Some((gr_sid, _)) = graph.report.gain_reduction_db {
        consumed_scratches.insert(gr_sid);
    }
    let mut out_sid_counts: HashMap<SigId, usize> = HashMap::new();
    for &out_id in &graph.outputs {
        *out_sid_counts.entry(out_id).or_insert(0) += 1;
    }
    let mut direct_out_by_sid: HashMap<SigId, usize> = HashMap::new();
    let mut direct_out_by_sc: HashMap<usize, usize> = HashMap::new();
    let mut direct_out_by_ch: HashMap<usize, usize> = HashMap::new();
    for (ch, &out_id) in graph.outputs.iter().enumerate() {
        if let Some(&sc_i) = layout.scratch_index.get(&out_id)
            && !consumed_scratches.contains(&out_id)
            && out_sid_counts.get(&out_id).copied().unwrap_or(0) == 1
        {
            direct_out_by_sid.insert(out_id, ch);
            direct_out_by_sc.insert(sc_i, ch);
            direct_out_by_ch.insert(ch, sc_i);
        }
    }

    out.push_str("        let mut base = 0usize;\n");
    out.push_str("        while base < num_frames {\n");
    out.push_str("            let len = (num_frames - base).min(CHUNK);\n");
    if !direct_out_by_ch.is_empty() {
        out.push_str("            let mut __out_iter = outputs.iter_mut();\n");
        for ch in 0..graph.outputs.len() {
            if let Some(&sc_i) = direct_out_by_ch.get(&ch) {
                let fallback = if cs.scratch_on_stack {
                    format!("&mut sc_{sc_i}[..len]")
                } else {
                    format!("&mut self.scratch_{sc_i}[..len]")
                };
                let _ = writeln!(
                    out,
                    "            let __out_dir_{ch}: &mut [f64] = match __out_iter.next() {{ Some(s) => &mut s[base..base + len], None => {fallback} }};"
                );
            } else {
                out.push_str("            let _ = __out_iter.next();\n");
            }
        }
    }
    if !mu.is_empty() {
        out.push_str("            for i in 0..len {\n");
        out.push_str("                self.advance_midi_sample();\n");
        for (idx, &sig) in mu.distinct_signals.iter().enumerate() {
            let src = midi_signal_rust_field(sig, mu);
            if cs.scratch_on_stack {
                let _ = writeln!(out, "                midi_stg_{idx}[i] = {src};");
            } else {
                let _ = writeln!(out, "                self.midi_stg_{idx}[i] = {src};");
            }
        }
        out.push_str("            }\n");
    }
    for ch in 0..ctx.num_inputs {
        let _ = writeln!(
            out,
            "            let in_{ch}: &[f64] = if {ch} < inputs.len() {{ &inputs[{ch}][base..base + len] }} else {{ &ZERO_CHUNK[..len] }};"
        );
    }

    let midi_stg_expr = |sig: MidiSignal, idx_var: &str| -> String {
        let m_i = mu
            .signal_slot(sig)
            .expect("MIDI signal registered in distinct_signals");
        if cs.scratch_on_stack {
            format!("midi_stg_{m_i}[{idx_var}]")
        } else {
            format!("self.midi_stg_{m_i}[{idx_var}]")
        }
    };

    let scratch_expr = |sid: SigId, idx_var: &str| -> String {
        let sc_i = layout.scratch_index[&sid];
        if cs.scratch_on_stack {
            format!("sc_{sc_i}[{idx_var}]")
        } else {
            format!("self.scratch_{sc_i}[{idx_var}]")
        }
    };

    let scratch_write_expr = |sid: SigId, idx_var: &str| -> String {
        if let Some(&ch) = direct_out_by_sid.get(&sid) {
            format!("__out_dir_{ch}[{idx_var}]")
        } else {
            scratch_expr(sid, idx_var)
        }
    };

    let mut soa_counter = 0usize;

    for (s_idx, stage) in cs.stages.iter().enumerate() {
        match stage {
            LoopStage::StatelessChunk { nodes } => {
                let stage_set: HashSet<SigId> = nodes.iter().copied().collect();
                let fused_cmps = collect_stage_fused_cmps(graph, layout, nodes, &[]);
                let (hoisted_sliders, hoisted_cached) =
                    collect_stage_hoisted_invs(graph, layout, nodes, &[]);
                let hs_set: HashSet<usize> = hoisted_sliders.iter().copied().collect();
                let hc_set: HashSet<SigId> = hoisted_cached.iter().copied().collect();
                out.push_str("            {\n");
                for &idx in &hoisted_sliders {
                    let _ = writeln!(out, "                let __hs_{idx} = self.sliders[{idx}];");
                }
                for &cid in &hoisted_cached {
                    let _ = writeln!(
                        out,
                        "                let __hc_{} = self.c_{};",
                        cid.0, cid.0
                    );
                }
                out.push_str("                for i in 0..len {\n");
                let lookup = |sid: SigId| -> Option<String> {
                    if let SigNode::Input(ch) = graph.node(sid) {
                        return Some(format!("in_{ch}[i]"));
                    }
                    if let SigNode::Midi(sig) = graph.node(sid) {
                        return Some(midi_stg_expr(*sig, "i"));
                    }
                    if stage_set.contains(&sid) {
                        return Some(format!("v_{}", sid.0));
                    }
                    if hc_set.contains(&sid) {
                        return Some(format!("__hc_{}", sid.0));
                    }
                    if let SigNode::Slider(idx) = graph.node(sid)
                        && hs_set.contains(idx)
                    {
                        return Some(format!("__hs_{idx}"));
                    }
                    if layout.scratch_index.contains_key(&sid) {
                        return Some(scratch_expr(sid, "i"));
                    }
                    None
                };
                for &sid in nodes {
                    if layout.fma_consumed_muls.contains(&sid) || fused_cmps.contains(&sid) {
                        continue;
                    }
                    let expr = emit_cached_or_leaf_expr(
                        graph,
                        sid,
                        layout,
                        Some(&lookup),
                        layout.fast_math,
                        Some(&fused_cmps),
                    );
                    let _ = writeln!(out, "                    let v_{} = {expr};", sid.0);
                    if layout.scratch_index.contains_key(&sid) {
                        let dst = scratch_write_expr(sid, "i");
                        let _ = writeln!(out, "                    {dst} = v_{};", sid.0);
                    }
                }
                out.push_str("                }\n");
                out.push_str("            }\n");
            }
            LoopStage::RecursiveScc { nodes, rec_groups } => {
                let stage_set: HashSet<SigId> = nodes.iter().copied().collect();
                let rec_set: HashSet<RecGroupId> = rec_groups.iter().copied().collect();
                let fused_cmps = collect_stage_fused_cmps(graph, layout, nodes, rec_groups);
                let (hoisted_sliders, hoisted_cached) =
                    collect_stage_hoisted_invs(graph, layout, nodes, rec_groups);
                let hs_set: HashSet<usize> = hoisted_sliders.iter().copied().collect();
                let hc_set: HashSet<SigId> = hoisted_cached.iter().copied().collect();

                // Hoist SCC recursive states and non-SoA ring-buffer cursors/slices across `0..len`
                // so inner sample loops avoid per-sample struct reloads/stores and bounds checks.
                let mut hoisted_rings: Vec<(SigId, usize, usize)> = Vec::new();
                for &sid in nodes {
                    if matches!(graph.node(sid), SigNode::Delay { .. })
                        && !layout.delay_soa.contains_key(&sid)
                        && let Some(dp) = layout.delay_plans.get(&sid)
                        && dp.shared_rec.is_none()
                        && let DelayStorage::RingBuffer { cap, mask } = dp.storage
                    {
                        hoisted_rings.push((sid, cap, mask));
                    }
                }
                let hoisted_ring_set: HashSet<SigId> =
                    hoisted_rings.iter().map(|&(sid, _, _)| sid).collect();

                // Group hoisted rings by identical `(cap, mask)` to share one register `iota`.
                let mut ring_cap_groups: Vec<(usize, usize, Vec<SigId>)> = Vec::new();
                let mut ring_cap_map: HashMap<usize, usize> = HashMap::new();
                for &(sid, cap, mask) in &hoisted_rings {
                    if let Some(&g) = ring_cap_map.get(&cap) {
                        ring_cap_groups[g].2.push(sid);
                    } else {
                        let g = ring_cap_groups.len();
                        ring_cap_map.insert(cap, g);
                        ring_cap_groups.push((cap, mask, vec![sid]));
                    }
                }

                // Pre-collect invariant delay offsets for hoisted rings so `f64::trunc` / `gedk_sat_idx`
                // runs once before `for i in 0..len` (or folds to a `usize` literal).
                let mut hoisted_ring_const_d: HashMap<SigId, usize> = HashMap::new();
                let mut hoisted_ring_inv_d: HashMap<SigId, String> = HashMap::new();
                let pre_lookup = |sid: SigId| -> Option<String> {
                    if hc_set.contains(&sid) {
                        return Some(format!("__hc_{}", sid.0));
                    }
                    if let SigNode::Slider(idx) = graph.node(sid)
                        && hs_set.contains(idx)
                    {
                        return Some(format!("__hs_{idx}"));
                    }
                    None
                };
                for &(sid, _, _) in &hoisted_rings {
                    if let SigNode::Delay { delay, .. } = graph.node(sid) {
                        let dp = &layout.delay_plans[&sid];
                        if let SigNode::Const(v) = graph.node(*delay) {
                            let d_usize = if dp.elide_saturation {
                                v.trunc() as usize
                            } else if !v.is_finite() || *v <= 0.0 {
                                0
                            } else {
                                (v.trunc() as usize).min(dp.max_delay)
                            };
                            hoisted_ring_const_d.insert(sid, d_usize);
                        } else if ctx.compiled.rates[delay.0] != Rate::Sample {
                            let ed = operand_ref(graph, *delay, layout, Some(&pre_lookup));
                            let idx_expr = if dp.elide_saturation {
                                format!("(f64::trunc({ed}) as usize)")
                            } else {
                                format!("gedk_sat_idx({ed}, {})", dp.max_delay)
                            };
                            hoisted_ring_inv_d.insert(sid, idx_expr);
                        }
                    }
                }

                out.push_str("            {\n");
                for &idx in &hoisted_sliders {
                    let _ = writeln!(out, "                let __hs_{idx} = self.sliders[{idx}];");
                }
                for &cid in &hoisted_cached {
                    let _ = writeln!(
                        out,
                        "                let __hc_{} = self.c_{};",
                        cid.0, cid.0
                    );
                }
                for &rg_id in rec_groups {
                    let rg = &graph.rec_groups[rg_id.0];
                    for lane in 0..rg.width {
                        let rf = layout.rec_field(rg_id, lane);
                        let _ = writeln!(
                            out,
                            "                let mut __hr_{}_{lane} = {rf};",
                            rg_id.0
                        );
                    }
                }
                for &(sid, cap, _) in &hoisted_rings {
                    let nid = sid.0;
                    if layout.inline_rings.contains(&sid) {
                        let padded = cap + 2;
                        let _ = writeln!(
                            out,
                            "                let __db_{nid}: &mut [f64; {padded}] = &mut self.del_{nid};"
                        );
                    } else {
                        let _ = writeln!(
                            out,
                            "                let __db_{nid}: &mut [f64] = &mut self.del_{nid}[..{cap}];"
                        );
                    }
                    if let Some(expr) = hoisted_ring_inv_d.get(&sid) {
                        let _ = writeln!(out, "                let __hd_{nid}: usize = {expr};");
                    }
                }
                for (cg, &(_, mask, ref sids)) in ring_cap_groups.iter().enumerate() {
                    let first_nid = sids[0].0;
                    let _ = writeln!(
                        out,
                        "                let mut __hi_g{cg}: usize = self.del_{first_nid}_iota & {mask};"
                    );
                }

                // Pass E3: Delay-Cut `RecursiveScc` chunk splitting (0-ULP bit-exact).
                // When every delay in the SCC is a hoisted ring with constant `CHUNK <= d < cap`,
                // all delay reads over `0..len` are strictly disjoint from writes over `0..len`,
                // letting us pre-read delays, run pre-core stateless ops (e.g. Hadamard) in AVX-512,
                // run the lean core recurrence (e.g. 4x 1-pole dampers) register-only, and write
                // back contiguously in AVX-512!
                let all_delays_cuttable = !hoisted_rings.is_empty()
                    && nodes.iter().all(|&sid| {
                        if matches!(graph.node(sid), SigNode::Delay { .. }) {
                            hoisted_ring_set.contains(&sid)
                                && hoisted_ring_const_d.get(&sid).is_some_and(|&d| {
                                    let DelayStorage::RingBuffer { cap, .. } =
                                        layout.delay_plans[&sid].storage
                                    else {
                                        return false;
                                    };
                                    d >= chunk && d < cap
                                })
                        } else {
                            true
                        }
                    });

                let mut delay_out_recs: HashMap<(RecGroupId, usize), SigId> = HashMap::new();
                let mut core_recs: Vec<(RecGroupId, usize)> = Vec::new();
                if all_delays_cuttable {
                    for &rg_id in rec_groups {
                        let rg = &graph.rec_groups[rg_id.0];
                        for (lane, &next_id) in rg.next.iter().enumerate() {
                            if hoisted_ring_set.contains(&next_id) {
                                delay_out_recs.insert((rg_id, lane), next_id);
                            } else {
                                core_recs.push((rg_id, lane));
                            }
                        }
                    }
                }

                if all_delays_cuttable && !delay_out_recs.is_empty() {
                    let core_rec_set: HashSet<(RecGroupId, usize)> =
                        core_recs.iter().copied().collect();

                    // Forward propagation: which nodes transitively depend on a `CoreRec` `RecPrev`?
                    let mut dep_core: HashSet<SigId> = HashSet::new();
                    for &sid in nodes {
                        if hoisted_ring_set.contains(&sid) {
                            continue;
                        }
                        if let SigNode::RecPrev { group, lane } = graph.node(sid) {
                            if core_rec_set.contains(&(*group, *lane)) {
                                dep_core.insert(sid);
                            }
                            continue;
                        }
                        let mut deps_on_core = false;
                        if let Some(fma) = layout.fma_plans.get(&sid) {
                            if dep_core.contains(&fma.a)
                                || dep_core.contains(&fma.b)
                                || dep_core.contains(&fma.c)
                            {
                                deps_on_core = true;
                            }
                        } else if let SigNode::Select {
                            cond,
                            when_true,
                            when_false,
                        } = graph.node(sid)
                        {
                            if dep_core.contains(when_true) || dep_core.contains(when_false) {
                                deps_on_core = true;
                            }
                            if fused_cmps.contains(cond) {
                                if let SigNode::Binary(_, cl, cr) = graph.node(*cond)
                                    && (dep_core.contains(cl) || dep_core.contains(cr))
                                {
                                    deps_on_core = true;
                                }
                            } else if dep_core.contains(cond) {
                                deps_on_core = true;
                            }
                        } else {
                            visit_node_operands(graph.node(sid), |op| {
                                if dep_core.contains(&op) {
                                    deps_on_core = true;
                                }
                            });
                        }
                        if deps_on_core {
                            dep_core.insert(sid);
                        }
                    }

                    // Backward propagation: which `dep_core` nodes feed a `CoreRec`'s `next`?
                    let mut feeds_core: HashSet<SigId> = HashSet::new();
                    for &(rg_id, lane) in &core_recs {
                        let nid = graph.rec_groups[rg_id.0].next[lane];
                        if dep_core.contains(&nid) {
                            feeds_core.insert(nid);
                        }
                    }
                    for &sid in nodes.iter().rev() {
                        if !feeds_core.contains(&sid) {
                            continue;
                        }
                        if let Some(fma) = layout.fma_plans.get(&sid) {
                            for op in [fma.a, fma.b, fma.c] {
                                if dep_core.contains(&op) {
                                    feeds_core.insert(op);
                                }
                            }
                        } else if let SigNode::Select {
                            cond,
                            when_true,
                            when_false,
                        } = graph.node(sid)
                        {
                            for op in [*when_true, *when_false] {
                                if dep_core.contains(&op) {
                                    feeds_core.insert(op);
                                }
                            }
                            if fused_cmps.contains(cond) {
                                if let SigNode::Binary(_, cl, cr) = graph.node(*cond) {
                                    if dep_core.contains(cl) {
                                        feeds_core.insert(*cl);
                                    }
                                    if dep_core.contains(cr) {
                                        feeds_core.insert(*cr);
                                    }
                                }
                            } else if dep_core.contains(cond) {
                                feeds_core.insert(*cond);
                            }
                        } else {
                            visit_node_operands(graph.node(sid), |op| {
                                if dep_core.contains(&op) {
                                    feeds_core.insert(op);
                                }
                            });
                        }
                    }

                    // Partition non-delay, non-DelayOutRec-RecPrev nodes into Phase A, B, C.
                    let mut phase_a: Vec<SigId> = Vec::new();
                    let mut phase_b: Vec<SigId> = Vec::new();
                    let mut phase_c: Vec<SigId> = Vec::new();
                    for &sid in nodes {
                        if hoisted_ring_set.contains(&sid)
                            || layout.fma_consumed_muls.contains(&sid)
                            || fused_cmps.contains(&sid)
                        {
                            continue;
                        }
                        if let SigNode::RecPrev { group, lane } = graph.node(sid)
                            && delay_out_recs.contains_key(&(*group, *lane))
                        {
                            continue;
                        }
                        if !dep_core.contains(&sid) {
                            phase_a.push(sid);
                        } else if feeds_core.contains(&sid) {
                            phase_b.push(sid);
                        } else {
                            phase_c.push(sid);
                        }
                    }
                    let phase_a_set: HashSet<SigId> = phase_a.iter().copied().collect();
                    let phase_b_set: HashSet<SigId> = phase_b.iter().copied().collect();
                    let phase_c_set: HashSet<SigId> = phase_c.iter().copied().collect();

                    // Collect nodes that cross from Phase A -> B/C/ring-input or Phase B -> C/ring-input.
                    let mut buf_nodes: HashSet<SigId> = HashSet::new();
                    let mut check_cross = |sid: SigId, cur_phase: &HashSet<SigId>| {
                        let mut mark_op = |op: SigId| {
                            if !cur_phase.contains(&op)
                                && (phase_a_set.contains(&op) || phase_b_set.contains(&op))
                            {
                                buf_nodes.insert(op);
                            }
                        };
                        if let Some(fma) = layout.fma_plans.get(&sid) {
                            mark_op(fma.a);
                            mark_op(fma.b);
                            mark_op(fma.c);
                        } else if let SigNode::Select {
                            cond,
                            when_true,
                            when_false,
                        } = graph.node(sid)
                        {
                            mark_op(*when_true);
                            mark_op(*when_false);
                            if fused_cmps.contains(cond) {
                                if let SigNode::Binary(_, cl, cr) = graph.node(*cond) {
                                    mark_op(*cl);
                                    mark_op(*cr);
                                }
                            } else {
                                mark_op(*cond);
                            }
                        } else {
                            visit_node_operands(graph.node(sid), mark_op);
                        }
                    };
                    for &sid in &phase_b {
                        check_cross(sid, &phase_b_set);
                    }
                    for &sid in &phase_c {
                        check_cross(sid, &phase_c_set);
                    }
                    for &(rg_id, lane) in &core_recs {
                        let op = graph.rec_groups[rg_id.0].next[lane];
                        if phase_a_set.contains(&op) {
                            buf_nodes.insert(op);
                        }
                    }
                    for &(sid, _, _) in &hoisted_rings {
                        if let SigNode::Delay { input, .. } = graph.node(sid)
                            && (phase_a_set.contains(input) || phase_b_set.contains(input))
                        {
                            buf_nodes.insert(*input);
                        }
                    }

                    // Phase 0: Pre-read all hoisted rings into scratch or local `[f64; CHUNK]`.
                    let ring_buf_name = |sid: SigId| -> String {
                        if let Some(&dir_ch) = direct_out_by_sid.get(&sid) {
                            format!("__out_dir_{dir_ch}")
                        } else if let Some(&sc_i) = layout.scratch_index.get(&sid) {
                            if cs.scratch_on_stack {
                                format!("sc_{sc_i}")
                            } else {
                                format!("self.scratch_{sc_i}")
                            }
                        } else {
                            format!("__dr_{}", sid.0)
                        }
                    };
                    for &(sid, cap, mask) in &hoisted_rings {
                        let nid = sid.0;
                        let cg = ring_cap_map[&cap];
                        let d_lit = hoisted_ring_const_d[&sid];
                        if !layout.scratch_index.contains_key(&sid) {
                            let _ = writeln!(
                                out,
                                "                let mut __dr_{nid} = [0.0_f64; CHUNK];"
                            );
                        }
                        let dst = ring_buf_name(sid);
                        let _ = writeln!(
                            out,
                            "                {{\n\
                             \x20                   let __rs = __hi_g{cg}.wrapping_sub({d_lit}usize) & {mask};\n\
                             \x20                   if len == CHUNK && __rs <= {} {{\n\
                             \x20                       let __src: &[f64; CHUNK] = std::convert::TryInto::try_into(&__db_{nid}[__rs..__rs + CHUNK]).unwrap();\n\
                             \x20                       let __dst: &mut [f64; CHUNK] = std::convert::TryInto::try_into(&mut {dst}[..CHUNK]).unwrap();\n\
                             \x20                       *__dst = *__src;\n\
                             \x20                   }} else if __rs + len <= {cap} {{\n\
                             \x20                       {dst}[..len].copy_from_slice(&__db_{nid}[__rs..__rs + len]);\n\
                             \x20                   }} else {{\n\
                             \x20                       let __f = {cap} - __rs;\n\
                             \x20                       {dst}[..__f].copy_from_slice(&__db_{nid}[__rs..{cap}]);\n\
                             \x20                       {dst}[__f..len].copy_from_slice(&__db_{nid}[..len - __f]);\n\
                             \x20                   }}\n\
                             \x20               }}",
                            cap - chunk
                        );
                    }
                    // Build shifted `DelayOutRec` buffers `ry_{rg}_{lane}[0..len]` and advance `__hr`.
                    let mut delay_out_keys: Vec<(RecGroupId, usize)> =
                        delay_out_recs.keys().copied().collect();
                    delay_out_keys.sort_unstable();
                    for &(rg_id, lane) in &delay_out_keys {
                        let delay_sid = delay_out_recs[&(rg_id, lane)];
                        let src = ring_buf_name(delay_sid);
                        let _ = writeln!(
                            out,
                            "                let mut __ry_{}_{lane} = [0.0_f64; CHUNK];\n\
                             \x20               __ry_{}_{lane}[0] = __hr_{}_{lane};\n\
                             \x20               if len == CHUNK {{\n\
                             \x20                   let __s: &[f64; CHUNK - 1] = std::convert::TryInto::try_into(&{src}[..CHUNK - 1]).unwrap();\n\
                             \x20                   let __d: &mut [f64; CHUNK - 1] = std::convert::TryInto::try_into(&mut __ry_{}_{lane}[1..CHUNK]).unwrap();\n\
                             \x20                   *__d = *__s;\n\
                             \x20               }} else if len > 1 {{\n\
                             \x20                   __ry_{}_{lane}[1..len].copy_from_slice(&{src}[..len - 1]);\n\
                             \x20               }}\n\
                             \x20               __hr_{}_{lane} = {src}[len - 1];",
                            rg_id.0, rg_id.0, rg_id.0, rg_id.0, rg_id.0, rg_id.0
                        );
                    }
                    let mut buf_sorted: Vec<SigId> = buf_nodes.iter().copied().collect();
                    buf_sorted.sort_unstable();
                    for &sid in &buf_sorted {
                        let _ = writeln!(
                            out,
                            "                let mut __dc_{} = [0.0_f64; CHUNK];",
                            sid.0
                        );
                    }

                    // Helper to resolve operands inside Phase A, B, or C.
                    let resolve_dc = |sid: SigId,
                                      cur_phase: &HashSet<SigId>,
                                      allow_core_rec: bool|
                     -> Option<String> {
                        if let SigNode::Input(ch) = graph.node(sid) {
                            return Some(format!("in_{ch}[i]"));
                        }
                        if let SigNode::Midi(sig) = graph.node(sid) {
                            return Some(midi_stg_expr(*sig, "i"));
                        }
                        if let SigNode::RecPrev { group, lane } = graph.node(sid) {
                            if delay_out_recs.contains_key(&(*group, *lane)) {
                                return Some(format!("__ry_{}_{lane}[i]", group.0));
                            }
                            if allow_core_rec && core_rec_set.contains(&(*group, *lane)) {
                                return Some(format!("__hr_{}_{lane}", group.0));
                            }
                        }
                        if hoisted_ring_set.contains(&sid) {
                            return Some(format!("{}[i]", ring_buf_name(sid)));
                        }
                        if cur_phase.contains(&sid) {
                            return Some(format!("v_{}", sid.0));
                        }
                        if buf_nodes.contains(&sid) {
                            return Some(format!("__dc_{}[i]", sid.0));
                        }
                        if hc_set.contains(&sid) {
                            return Some(format!("__hc_{}", sid.0));
                        }
                        if let SigNode::Slider(idx) = graph.node(sid)
                            && hs_set.contains(idx)
                        {
                            return Some(format!("__hs_{idx}"));
                        }
                        if layout.scratch_index.contains_key(&sid) {
                            return Some(scratch_expr(sid, "i"));
                        }
                        None
                    };

                    // Phase A: Pre-Core Stateless (vectorizes 8-wide in AVX-512!).
                    if !phase_a.is_empty() {
                        out.push_str("                for i in 0..len {\n");
                        let lookup_a = |sid: SigId| resolve_dc(sid, &phase_a_set, false);
                        for &sid in &phase_a {
                            let expr = emit_cached_or_leaf_expr(
                                graph,
                                sid,
                                layout,
                                Some(&lookup_a),
                                layout.fast_math,
                                Some(&fused_cmps),
                            );
                            let _ = writeln!(out, "                    let v_{} = {expr};", sid.0);
                            if buf_nodes.contains(&sid) {
                                let _ = writeln!(
                                    out,
                                    "                    __dc_{}[i] = v_{};",
                                    sid.0, sid.0
                                );
                            }
                            if layout.scratch_index.contains_key(&sid) {
                                let dst = scratch_write_expr(sid, "i");
                                let _ = writeln!(out, "                    {dst} = v_{};", sid.0);
                            }
                        }
                        out.push_str("                }\n");
                    }

                    // Phase B: Core Recurrence (lean register-only loop, zero ring accesses!).
                    if !phase_b.is_empty() || !core_recs.is_empty() {
                        out.push_str("                for i in 0..len {\n");
                        let lookup_b = |sid: SigId| resolve_dc(sid, &phase_b_set, true);
                        for &sid in &phase_b {
                            if let SigNode::RecPrev { group, lane } = graph.node(sid)
                                && core_rec_set.contains(&(*group, *lane))
                            {
                                let _ = writeln!(
                                    out,
                                    "                    let v_{} = __hr_{}_{lane};",
                                    sid.0, group.0
                                );
                            } else {
                                let expr = emit_cached_or_leaf_expr(
                                    graph,
                                    sid,
                                    layout,
                                    Some(&lookup_b),
                                    layout.fast_math,
                                    Some(&fused_cmps),
                                );
                                let _ =
                                    writeln!(out, "                    let v_{} = {expr};", sid.0);
                            }
                            if buf_nodes.contains(&sid) {
                                let _ = writeln!(
                                    out,
                                    "                    __dc_{}[i] = v_{};",
                                    sid.0, sid.0
                                );
                            }
                            if layout.scratch_index.contains_key(&sid) {
                                let dst = scratch_write_expr(sid, "i");
                                let _ = writeln!(out, "                    {dst} = v_{};", sid.0);
                            }
                        }
                        for &(rg_id, lane) in &core_recs {
                            let next_id = graph.rec_groups[rg_id.0].next[lane];
                            let ev = operand_ref(graph, next_id, layout, Some(&lookup_b));
                            let _ = writeln!(
                                out,
                                "                    let __nr_{}_{lane} = {ev};",
                                rg_id.0
                            );
                        }
                        for &(rg_id, lane) in &core_recs {
                            let _ = writeln!(
                                out,
                                "                    __hr_{}_{lane} = __nr_{}_{lane};",
                                rg_id.0, rg_id.0
                            );
                        }
                        out.push_str("                }\n");
                    }

                    // Phase C: Post-Core Stateless + Contiguous Ring Writes (AVX-512!).
                    for &(sid, _, _) in &hoisted_rings {
                        let _ = writeln!(
                            out,
                            "                let mut __dw_{} = [0.0_f64; CHUNK];",
                            sid.0
                        );
                    }
                    out.push_str("                for i in 0..len {\n");
                    let lookup_c = |sid: SigId| resolve_dc(sid, &phase_c_set, false);
                    for &sid in &phase_c {
                        let expr = emit_cached_or_leaf_expr(
                            graph,
                            sid,
                            layout,
                            Some(&lookup_c),
                            layout.fast_math,
                            Some(&fused_cmps),
                        );
                        let _ = writeln!(out, "                    let v_{} = {expr};", sid.0);
                        if layout.scratch_index.contains_key(&sid) {
                            let dst = scratch_write_expr(sid, "i");
                            let _ = writeln!(out, "                    {dst} = v_{};", sid.0);
                        }
                    }
                    for &(sid, _, _) in &hoisted_rings {
                        let SigNode::Delay { input, .. } = graph.node(sid) else {
                            unreachable!();
                        };
                        let ei = operand_ref(graph, *input, layout, Some(&lookup_c));
                        let _ = writeln!(out, "                    __dw_{}[i] = {ei};", sid.0);
                    }
                    out.push_str("                }\n");
                    for &(sid, cap, _) in &hoisted_rings {
                        let nid = sid.0;
                        let cg = ring_cap_map[&cap];
                        let _ = writeln!(
                            out,
                            "                if len == CHUNK && __hi_g{cg} <= {} {{\n\
                             \x20                   let __dst: &mut [f64; CHUNK] = std::convert::TryInto::try_into(&mut __db_{nid}[__hi_g{cg}..__hi_g{cg} + CHUNK]).unwrap();\n\
                             \x20                   *__dst = __dw_{nid};\n\
                             \x20               }} else if __hi_g{cg} + len <= {cap} {{\n\
                             \x20                   __db_{nid}[__hi_g{cg}..__hi_g{cg} + len].copy_from_slice(&__dw_{nid}[..len]);\n\
                             \x20               }} else {{\n\
                             \x20                   let __f = {cap} - __hi_g{cg};\n\
                             \x20                   __db_{nid}[__hi_g{cg}..{cap}].copy_from_slice(&__dw_{nid}[..__f]);\n\
                             \x20                   __db_{nid}[..len - __f].copy_from_slice(&__dw_{nid}[__f..len]);\n\
                             \x20               }}",
                            cap - chunk
                        );
                    }
                    for (cg, &(_, mask, _)) in ring_cap_groups.iter().enumerate() {
                        let _ = writeln!(
                            out,
                            "                __hi_g{cg} = (__hi_g{cg} + len) & {mask};"
                        );
                    }

                    for &rg_id in rec_groups {
                        let rg = &graph.rec_groups[rg_id.0];
                        for lane in 0..rg.width {
                            let rf = layout.rec_field(rg_id, lane);
                            let _ =
                                writeln!(out, "                {rf} = __hr_{}_{lane};", rg_id.0);
                        }
                    }
                    for (cg, &(_, _, ref sids)) in ring_cap_groups.iter().enumerate() {
                        for &sid in sids {
                            let nid = sid.0;
                            let _ =
                                writeln!(out, "                self.del_{nid}_iota = __hi_g{cg};");
                        }
                    }
                    out.push_str("            }\n");
                    continue;
                }

                out.push_str("                for i in 0..len {\n");
                let lookup = |sid: SigId| -> Option<String> {
                    if let SigNode::Input(ch) = graph.node(sid) {
                        return Some(format!("in_{ch}[i]"));
                    }
                    if let SigNode::Midi(sig) = graph.node(sid) {
                        return Some(midi_stg_expr(*sig, "i"));
                    }
                    if let SigNode::RecPrev { group, lane } = graph.node(sid)
                        && rec_set.contains(group)
                    {
                        return Some(format!("__hr_{}_{lane}", group.0));
                    }
                    if stage_set.contains(&sid) {
                        return Some(format!("v_{}", sid.0));
                    }
                    if hc_set.contains(&sid) {
                        return Some(format!("__hc_{}", sid.0));
                    }
                    if let SigNode::Slider(idx) = graph.node(sid)
                        && hs_set.contains(idx)
                    {
                        return Some(format!("__hs_{idx}"));
                    }
                    if layout.scratch_index.contains_key(&sid) {
                        return Some(scratch_expr(sid, "i"));
                    }
                    None
                };
                for &sid in nodes {
                    if layout.fma_consumed_muls.contains(&sid) || fused_cmps.contains(&sid) {
                        continue;
                    }
                    match graph.node(sid) {
                        SigNode::Delay { input, delay, .. } => {
                            let dp = &layout.delay_plans[&sid];
                            let ei = operand_ref(graph, *input, layout, Some(&lookup));
                            let ed = operand_ref(graph, *delay, layout, Some(&lookup));
                            if let Some((rg, lane)) = dp.shared_rec
                                && rec_set.contains(&rg)
                            {
                                let _ = writeln!(
                                    out,
                                    "                    let v_{} = __hr_{}_{lane};",
                                    sid.0, rg.0
                                );
                            } else if hoisted_ring_set.contains(&sid) {
                                let DelayStorage::RingBuffer { cap, mask } = dp.storage else {
                                    unreachable!();
                                };
                                let cg = ring_cap_map[&cap];
                                let nid = sid.0;
                                let _ = writeln!(out, "                    let __in_{nid} = {ei};");
                                let _ = writeln!(
                                    out,
                                    "                    __db_{nid}[__hi_g{cg}] = __in_{nid};"
                                );
                                if let Some(&d_lit) = hoisted_ring_const_d.get(&sid) {
                                    let _ = writeln!(
                                        out,
                                        "                    let v_{nid} = __db_{nid}[__hi_g{cg}.wrapping_sub({d_lit}usize) & {mask}];"
                                    );
                                } else if hoisted_ring_inv_d.contains_key(&sid) {
                                    let _ = writeln!(
                                        out,
                                        "                    let v_{nid} = __db_{nid}[__hi_g{cg}.wrapping_sub(__hd_{nid}) & {mask}];"
                                    );
                                } else {
                                    let idx_expr = if dp.elide_saturation {
                                        format!("(f64::trunc({ed}) as usize)")
                                    } else {
                                        format!("gedk_sat_idx({ed}, {})", dp.max_delay)
                                    };
                                    let _ = writeln!(
                                        out,
                                        "                    let __d_{nid} = {idx_expr};"
                                    );
                                    let _ = writeln!(
                                        out,
                                        "                    let v_{nid} = __db_{nid}[__hi_g{cg}.wrapping_sub(__d_{nid}) & {mask}];"
                                    );
                                }
                            } else {
                                emit_scalar_delay_stmt(
                                    sid,
                                    &ei,
                                    &ed,
                                    dp,
                                    layout,
                                    &format!("v_{}", sid.0),
                                    "                    ",
                                    out,
                                );
                            }
                        }
                        SigNode::RecPrev { group, lane } if rec_set.contains(group) => {
                            let _ = writeln!(
                                out,
                                "                    let v_{} = __hr_{}_{lane};",
                                sid.0, group.0
                            );
                        }
                        _ => {
                            let expr = emit_cached_or_leaf_expr(
                                graph,
                                sid,
                                layout,
                                Some(&lookup),
                                layout.fast_math,
                                Some(&fused_cmps),
                            );
                            let _ = writeln!(out, "                    let v_{} = {expr};", sid.0);
                        }
                    }
                    if layout.scratch_index.contains_key(&sid) {
                        let dst = scratch_write_expr(sid, "i");
                        let _ = writeln!(out, "                    {dst} = v_{};", sid.0);
                    }
                }
                for (cg, &(_, mask, _)) in ring_cap_groups.iter().enumerate() {
                    let _ = writeln!(
                        out,
                        "                    __hi_g{cg} = (__hi_g{cg} + 1) & {mask};"
                    );
                }
                // Update RecGroups belonging to this SCC simultaneously.
                for &rg_id in rec_groups {
                    let rg = &graph.rec_groups[rg_id.0];
                    for (lane, &next_id) in rg.next.iter().enumerate() {
                        let ev = operand_ref(graph, next_id, layout, Some(&lookup));
                        let _ = writeln!(
                            out,
                            "                    let __nr_{}_{lane} = {ev};",
                            rg_id.0
                        );
                    }
                }
                for &rg_id in rec_groups {
                    let rg = &graph.rec_groups[rg_id.0];
                    for lane in 0..rg.width {
                        let _ = writeln!(
                            out,
                            "                    __hr_{}_{lane} = __nr_{}_{lane};",
                            rg_id.0, rg_id.0
                        );
                    }
                }
                out.push_str("                }\n");

                for &rg_id in rec_groups {
                    let rg = &graph.rec_groups[rg_id.0];
                    for lane in 0..rg.width {
                        let rf = layout.rec_field(rg_id, lane);
                        let _ = writeln!(out, "                {rf} = __hr_{}_{lane};", rg_id.0);
                    }
                }
                for (cg, &(_, _, ref sids)) in ring_cap_groups.iter().enumerate() {
                    for &sid in sids {
                        let nid = sid.0;
                        let _ = writeln!(out, "                self.del_{nid}_iota = __hi_g{cg};");
                    }
                }
                out.push_str("            }\n");
            }
            LoopStage::SoaLanes { .. } => {
                let g_idx = soa_counter;
                soa_counter += 1;
                soa_plans[g_idx].emit_call(cs, &direct_out_by_sc, out);
            }
            LoopStage::Lookahead1p { channels } => {
                for (c_idx, ch) in channels.iter().enumerate() {
                    let src_slice = match graph.node(ch.src_node) {
                        SigNode::Input(in_ch) => format!("in_{in_ch}"),
                        SigNode::Midi(sig) => {
                            let m_i = mu
                                .signal_slot(*sig)
                                .expect("MIDI signal registered in distinct_signals");
                            if cs.scratch_on_stack {
                                format!("&midi_stg_{m_i}[..len]")
                            } else {
                                format!("&self.midi_stg_{m_i}[..len]")
                            }
                        }
                        _ => {
                            let sc_i = layout.scratch_index[&ch.src_node];
                            if cs.scratch_on_stack {
                                format!("&sc_{sc_i}[..len]")
                            } else {
                                format!("&self.scratch_{sc_i}[..len]")
                            }
                        }
                    };
                    if let Some(&dir_ch) = direct_out_by_sid.get(&ch.output_node) {
                        let _ = writeln!(
                            out,
                            "            __la_s{s_idx}_{c_idx}_r = gedk_one_pole_la4_hs_f64(__la_s{s_idx}_{c_idx}_a, __la_s{s_idx}_{c_idx}_b, __la_s{s_idx}_{c_idx}_r, {src_slice}, __out_dir_{dir_ch});"
                        );
                    } else if let Some(&sc_i) = layout.scratch_index.get(&ch.output_node) {
                        let dst_slice = if cs.scratch_on_stack {
                            format!("&mut sc_{sc_i}[..len]")
                        } else {
                            format!("&mut self.scratch_{sc_i}[..len]")
                        };
                        let _ = writeln!(
                            out,
                            "            __la_s{s_idx}_{c_idx}_r = gedk_one_pole_la4_hs_f64(__la_s{s_idx}_{c_idx}_a, __la_s{s_idx}_{c_idx}_b, __la_s{s_idx}_{c_idx}_r, {src_slice}, {dst_slice});"
                        );
                    } else {
                        let _ = writeln!(
                            out,
                            "            {{ let mut __la_sink = [0.0_f64; CHUNK]; __la_s{s_idx}_{c_idx}_r = gedk_one_pole_la4_hs_f64(__la_s{s_idx}_{c_idx}_a, __la_s{s_idx}_{c_idx}_b, __la_s{s_idx}_{c_idx}_r, {src_slice}, &mut __la_sink[..len]); }}"
                        );
                    }
                }
            }
            LoopStage::LookaheadBq { channels } => {
                for (c_idx, ch) in channels.iter().enumerate() {
                    let src_slice = match graph.node(ch.src_node) {
                        SigNode::Input(in_ch) => format!("in_{in_ch}"),
                        SigNode::Midi(sig) => {
                            let m_i = mu
                                .signal_slot(*sig)
                                .expect("MIDI signal registered in distinct_signals");
                            if cs.scratch_on_stack {
                                format!("&midi_stg_{m_i}[..len]")
                            } else {
                                format!("&self.midi_stg_{m_i}[..len]")
                            }
                        }
                        _ => {
                            let sc_i = layout.scratch_index[&ch.src_node];
                            if cs.scratch_on_stack {
                                format!("&sc_{sc_i}[..len]")
                            } else {
                                format!("&self.scratch_{sc_i}[..len]")
                            }
                        }
                    };
                    match &ch.output {
                        LookaheadBqStageOutput::Single { output_node, .. } => {
                            if let Some(&dir_ch) = direct_out_by_sid.get(output_node) {
                                let _ = writeln!(
                                    out,
                                    "            gedk_biquad_ss_la4_f64(&__lbq_s{s_idx}_{c_idx}_c, &mut __lbq_s{s_idx}_{c_idx}_st, {src_slice}, __out_dir_{dir_ch});"
                                );
                            } else if let Some(&sc_i) = layout.scratch_index.get(output_node) {
                                let dst_slice = if cs.scratch_on_stack {
                                    format!("&mut sc_{sc_i}[..len]")
                                } else {
                                    format!("&mut self.scratch_{sc_i}[..len]")
                                };
                                let _ = writeln!(
                                    out,
                                    "            gedk_biquad_ss_la4_f64(&__lbq_s{s_idx}_{c_idx}_c, &mut __lbq_s{s_idx}_{c_idx}_st, {src_slice}, {dst_slice});"
                                );
                            } else {
                                let _ = writeln!(
                                    out,
                                    "            {{ let mut __lbq_sink = [0.0_f64; CHUNK]; gedk_biquad_ss_la4_f64(&__lbq_s{s_idx}_{c_idx}_c, &mut __lbq_s{s_idx}_{c_idx}_st, {src_slice}, &mut __lbq_sink[..len]); }}"
                                );
                            }
                        }
                        LookaheadBqStageOutput::Dual {
                            output_node_a,
                            output_node_b,
                            ..
                        } => {
                            let dir_a = direct_out_by_sid.get(output_node_a).copied();
                            let dir_b = direct_out_by_sid.get(output_node_b).copied();
                            let sc_a = layout.scratch_index.get(output_node_a).copied();
                            let sc_b = layout.scratch_index.get(output_node_b).copied();
                            out.push_str("            {\n");
                            if dir_a.is_none() && sc_a.is_none() {
                                out.push_str(
                                    "                let mut __lbq_sink_a = [0.0_f64; CHUNK];\n",
                                );
                            }
                            if dir_b.is_none() && sc_b.is_none() {
                                out.push_str(
                                    "                let mut __lbq_sink_b = [0.0_f64; CHUNK];\n",
                                );
                            }
                            let dst_a = match (dir_a, sc_a) {
                                (Some(ch), _) => format!("__out_dir_{ch}"),
                                (None, Some(i)) if cs.scratch_on_stack => {
                                    format!("&mut sc_{i}[..len]")
                                }
                                (None, Some(i)) => format!("&mut self.scratch_{i}[..len]"),
                                (None, None) => "&mut __lbq_sink_a[..len]".to_string(),
                            };
                            let dst_b = match (dir_b, sc_b) {
                                (Some(ch), _) => format!("__out_dir_{ch}"),
                                (None, Some(i)) if cs.scratch_on_stack => {
                                    format!("&mut sc_{i}[..len]")
                                }
                                (None, Some(i)) => format!("&mut self.scratch_{i}[..len]"),
                                (None, None) => "&mut __lbq_sink_b[..len]".to_string(),
                            };
                            let _ = writeln!(
                                out,
                                "                gedk_biquad_ss_la4_2out_f64(&__lbq_s{s_idx}_{c_idx}_c, &mut __lbq_s{s_idx}_{c_idx}_st, {src_slice}, {dst_a}, {dst_b});"
                            );
                            out.push_str("            }\n");
                        }
                    }
                }
            }
            LoopStage::Taps { tap_indices } => {
                out.push_str("            for i in 0..len {\n");
                let lookup = |sid: SigId| -> Option<String> {
                    if let SigNode::Input(ch) = graph.node(sid) {
                        return Some(format!("in_{ch}[i]"));
                    }
                    if let SigNode::Midi(sig) = graph.node(sid) {
                        return Some(midi_stg_expr(*sig, "i"));
                    }
                    if layout.scratch_index.contains_key(&sid) {
                        return Some(scratch_expr(sid, "i"));
                    }
                    None
                };
                for &t_idx in tap_indices {
                    emit_tap_stmt(
                        ctx,
                        layout,
                        t_idx,
                        &graph.taps[t_idx],
                        Some(&lookup),
                        "                ",
                        out,
                    );
                }
                out.push_str("            }\n");
            }
        }
    }

    // Write output channels for this chunk (skip channels already written directly via `__out_dir_*`).
    for (ch, &out_id) in graph.outputs.iter().enumerate() {
        if direct_out_by_ch.contains_key(&ch) {
            continue;
        }
        let _ = writeln!(out, "            if {ch} < outputs.len() {{");
        let _ = writeln!(
            out,
            "                let out_ch = &mut outputs[{ch}][base..base + len];"
        );
        if let SigNode::Input(in_ch) = graph.node(out_id) {
            let _ = writeln!(out, "                out_ch.copy_from_slice(in_{in_ch});");
        } else if let SigNode::Midi(sig) = graph.node(out_id) {
            let m_i = mu
                .signal_slot(*sig)
                .expect("MIDI signal registered in distinct_signals");
            if cs.scratch_on_stack {
                let _ = writeln!(
                    out,
                    "                out_ch.copy_from_slice(&midi_stg_{m_i}[..len]);"
                );
            } else {
                let _ = writeln!(
                    out,
                    "                out_ch.copy_from_slice(&self.midi_stg_{m_i}[..len]);"
                );
            }
        } else if layout.scratch_index.contains_key(&out_id) {
            let sc_i = layout.scratch_index[&out_id];
            if cs.scratch_on_stack {
                let _ = writeln!(
                    out,
                    "                out_ch.copy_from_slice(&sc_{sc_i}[..len]);"
                );
            } else {
                let _ = writeln!(
                    out,
                    "                out_ch.copy_from_slice(&self.scratch_{sc_i}[..len]);"
                );
            }
        } else {
            let ev = operand_ref(graph, out_id, layout, None);
            let _ = writeln!(out, "                out_ch.fill({ev});");
        }
        out.push_str("            }\n");
    }
    if let Some((gr_sid, _)) = graph.report.gain_reduction_db {
        let gr_expr = if let SigNode::Input(in_ch) = graph.node(gr_sid) {
            format!("in_{in_ch}[len - 1]")
        } else if let SigNode::Midi(sig) = graph.node(gr_sid) {
            let m_i = mu
                .signal_slot(*sig)
                .expect("MIDI signal registered in distinct_signals");
            if cs.scratch_on_stack {
                format!("midi_stg_{m_i}[len - 1]")
            } else {
                format!("self.midi_stg_{m_i}[len - 1]")
            }
        } else if layout.scratch_index.contains_key(&gr_sid) {
            let sc_i = layout.scratch_index[&gr_sid];
            if cs.scratch_on_stack {
                format!("sc_{sc_i}[len - 1]")
            } else {
                format!("self.scratch_{sc_i}[len - 1]")
            }
        } else {
            operand_ref(graph, gr_sid, layout, None)
        };
        let _ = writeln!(out, "            self.ext_gr_meter = {gr_expr};");
    }

    out.push_str("            base += len;\n");
    out.push_str("        }\n");

    // Store back hoisted SoA and Lookahead1p recursive state registers once per block!
    for plan in &soa_plans {
        plan.emit_block_epilogue(out);
    }
    for (s_idx, stage) in cs.stages.iter().enumerate() {
        match stage {
            LoopStage::Lookahead1p { channels } => {
                for (c_idx, ch) in channels.iter().enumerate() {
                    let rf = layout.rec_field(ch.rec_group, 0);
                    let _ = writeln!(out, "        {rf} = __la_s{s_idx}_{c_idx}_r;");
                }
            }
            LoopStage::LookaheadBq { channels } => {
                for (c_idx, ch) in channels.iter().enumerate() {
                    let rf0 = layout.rec_field(ch.rec_group, ch.state_lanes[0]);
                    let rf1 = layout.rec_field(ch.rec_group, ch.state_lanes[1]);
                    let _ = writeln!(out, "        {rf0} = __lbq_s{s_idx}_{c_idx}_st[0];");
                    let _ = writeln!(out, "        {rf1} = __lbq_s{s_idx}_{c_idx}_st[1];");
                }
            }
            _ => {}
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
enum SoaSampleSrc {
    Input(usize),
    Midi(usize),
    Scratch(usize),
}

#[derive(Debug, Clone)]
enum SoaSampleLane {
    Slice(usize),
    Const(f64),
    ScalarInv(usize),
}

#[derive(Debug, Clone)]
enum SoaOperand {
    Step(usize),
    ConstScalar(f64),
    ConstVec(usize),
    ScalarInv(usize),
    VecInv(usize),
    SampleScalar(usize),
    SampleVec(usize),
}

fn cmp_op_rs(op: BinaryOp) -> Option<&'static str> {
    match op {
        BinaryOp::Eq => Some("=="),
        BinaryOp::Ne => Some("!="),
        BinaryOp::Lt => Some("<"),
        BinaryOp::Le => Some("<="),
        BinaryOp::Gt => Some(">"),
        BinaryOp::Ge => Some(">="),
        _ => None,
    }
}

fn node_is_libm_call(graph: &SignalGraph, sid: SigId, fast_math: bool) -> bool {
    match graph.node(sid) {
        SigNode::Binary(BinaryOp::Pow, a, _) | SigNode::Math2(MathFn2::Pow, a, _) => {
            if fast_math
                && let SigNode::Const(base) = graph.node(*a)
                && *base > 0.0
                && base.is_finite()
            {
                false
            } else {
                true
            }
        }
        SigNode::Math1(f, _) => match f {
            MathFn1::Sin
            | MathFn1::Cos
            | MathFn1::Tan
            | MathFn1::Exp
            | MathFn1::Log
            | MathFn1::Log10
            | MathFn1::Log2 => !fast_math,
            MathFn1::Asin | MathFn1::Acos | MathFn1::Atan => true,
            _ => false,
        },
        SigNode::Math2(MathFn2::Atan2, _, _) => true,
        _ => false,
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
enum LssCoeffRef {
    Zero,
    Const(f64),
    Slot(usize),
}

#[derive(Debug, Default)]
struct LssCoeffPool {
    exprs: Vec<VecCoeffExpr>,
}

impl LssCoeffPool {
    fn intern(&mut self, expr: &VecCoeffExpr) -> LssCoeffRef {
        if expr.is_zero() {
            return LssCoeffRef::Zero;
        }
        if let VecCoeffExpr::Const(v) = expr {
            return LssCoeffRef::Const(*v);
        }
        if let Some(pos) = self.exprs.iter().position(|e| e == expr) {
            return LssCoeffRef::Slot(pos);
        }
        let idx = self.exprs.len();
        self.exprs.push(expr.clone());
        LssCoeffRef::Slot(idx)
    }
}

#[derive(Debug, Clone)]
struct LssOutputCodegen {
    vec_c: Vec<LssCoeffRef>,
    coeff_d: LssCoeffRef,
    bias_y: LssCoeffRef,
    uses_next_state: bool,
}

impl LssOutputCodegen {
    fn from_form(form: &LinearOutputForm, pool: &mut LssCoeffPool) -> Self {
        Self {
            vec_c: form.vec_c.iter().map(|c| pool.intern(c)).collect(),
            coeff_d: pool.intern(&form.coeff_d),
            bias_y: pool.intern(&form.bias_y),
            uses_next_state: form.uses_next_state,
        }
    }
}

fn eval_vec_coeff_lane_rs(expr: &VecCoeffExpr, tag: &str, l: usize) -> String {
    match expr {
        VecCoeffExpr::Zero => "0.0_f64".to_string(),
        VecCoeffExpr::Const(v) => f64_lit(*v),
        VecCoeffExpr::Inv(slot) => format!("__lss_bi_{tag}_{slot}[{l}]"),
        VecCoeffExpr::Neg(a) => format!("(-({}))", eval_vec_coeff_lane_rs(a, tag, l)),
        VecCoeffExpr::Add(a, b) => format!(
            "({} + {})",
            eval_vec_coeff_lane_rs(a, tag, l),
            eval_vec_coeff_lane_rs(b, tag, l)
        ),
        VecCoeffExpr::Sub(a, b) => format!(
            "({} - {})",
            eval_vec_coeff_lane_rs(a, tag, l),
            eval_vec_coeff_lane_rs(b, tag, l)
        ),
        VecCoeffExpr::Mul(a, b) => format!(
            "({} * {})",
            eval_vec_coeff_lane_rs(a, tag, l),
            eval_vec_coeff_lane_rs(b, tag, l)
        ),
    }
}

#[allow(clippy::too_many_arguments)]
fn emit_lss_coeff_setup(
    graph: &SignalGraph,
    layout: &StateLayout,
    base_invariants: &[Vec<SigId>],
    pool: &LssCoeffPool,
    tag: &str,
    k: usize,
    indent: &str,
    out: &mut String,
) {
    if pool.exprs.is_empty() {
        return;
    }
    for (bi_idx, ids) in base_invariants.iter().enumerate() {
        let elems: Vec<String> = ids
            .iter()
            .map(|&sid| operand_ref(graph, sid, layout, None))
            .collect();
        let _ = writeln!(
            out,
            "{indent}let __lss_bi_{tag}_{bi_idx}: [f64; {k}] = [{}];",
            elems.join(", ")
        );
    }
    let vecs: Vec<String> = pool
        .exprs
        .iter()
        .map(|expr| {
            let elems: Vec<String> = (0..k)
                .map(|l| eval_vec_coeff_lane_rs(expr, tag, l))
                .collect();
            format!("[{}]", elems.join(", "))
        })
        .collect();
    let _ = writeln!(
        out,
        "{indent}let __soa_lss_c_{tag}: [[f64; {k}]; {}] = [{}];",
        pool.exprs.len(),
        vecs.join(", ")
    );
}

fn lss_coeff_lane_expr(c: LssCoeffRef, lane_expr: &str) -> Option<String> {
    match c {
        LssCoeffRef::Zero => None,
        LssCoeffRef::Const(v) => Some(f64_lit(v)),
        LssCoeffRef::Slot(idx) => Some(format!("lc_{idx}[{lane_expr}]")),
    }
}

fn emit_lss_affine_rs(
    terms: &[(LssCoeffRef, String)],
    base_expr: Option<String>,
    lane_expr: &str,
) -> String {
    let mut acc = base_expr;
    for (c, v) in terms.iter().rev() {
        match *c {
            LssCoeffRef::Zero => {}
            LssCoeffRef::Const(val) if val.to_bits() == 1.0_f64.to_bits() => {
                acc = match acc {
                    None => Some(v.clone()),
                    Some(a) => Some(format!("({v} + {a})")),
                };
            }
            LssCoeffRef::Const(val) if val.to_bits() == (-1.0_f64).to_bits() => {
                acc = match acc {
                    None => Some(format!("(-({v}))")),
                    Some(a) => Some(format!("({a} - {v})")),
                };
            }
            LssCoeffRef::Const(val) => {
                let lit = f64_lit(val);
                acc = match acc {
                    None => Some(format!("({lit} * {v})")),
                    Some(a) => Some(format!("gedk_fma::<HW_FMA>({lit}, {v}, {a})")),
                };
            }
            LssCoeffRef::Slot(idx) => {
                let ce = format!("lc_{idx}[{lane_expr}]");
                acc = match acc {
                    None => Some(format!("({ce} * {v})")),
                    Some(a) => Some(format!("gedk_fma::<HW_FMA>({ce}, {v}, {a})")),
                };
            }
        }
    }
    acc.unwrap_or_else(|| "0.0_f64".to_string())
}

fn emit_lss_output_expr(
    out_form: &LssOutputCodegen,
    n_rec: usize,
    x_expr: Option<&str>,
    lane_expr: &str,
) -> String {
    let bias_opt = lss_coeff_lane_expr(out_form.bias_y, lane_expr);
    let dx_opt = if let Some(xe) = x_expr
        && !matches!(out_form.coeff_d, LssCoeffRef::Zero)
    {
        Some(emit_lss_affine_rs(
            &[(out_form.coeff_d, xe.to_string())],
            bias_opt,
            lane_expr,
        ))
    } else {
        bias_opt
    };
    let st_prefix = if out_form.uses_next_state { "nr" } else { "r" };
    let terms: Vec<(LssCoeffRef, String)> = (0..n_rec)
        .map(|col| {
            (
                out_form.vec_c[col],
                format!("{st_prefix}_{col}[{lane_expr}]"),
            )
        })
        .collect();
    emit_lss_affine_rs(&terms, dx_opt, lane_expr)
}

/// Pass F2: Whole-block direct Delay-Decoupled SoA fast path (`0 ULP` bit-exact!).
/// When a graph has no MIDI/Taps/GR-meter, optional leading `StatelessChunk` pre-stages that only
/// produce constant-scaled inputs (`in_ch * c` or `in_ch`), and a single final delay-decoupled
/// `SoaLanes` stage writing 1:1 to all audio outputs (e.g. Karplus-Strong waveguide), bypasses all
/// `CHUNK` stack scratch buffers, eliminates the pre-stage loop by fusing input scaling directly
/// into the 8-wide AVX-512 time-vectorized Phase-2 loop, and calls the kernel ONCE per block.
struct DirectDelayDecoupledSoaFastPath {
    plan: SoaStagePlan,
    /// For each `plan.in_slices[i]`: `(input_channel, optional_const_scale)`.
    in_resolved: Vec<(usize, Option<f64>)>,
    /// Extracted `Option<f64>` per `plan.in_slices[i]` for codegen fusion.
    in_scales: Vec<Option<f64>>,
    /// For each `plan.out_scratches[pidx]`: destination output channel `0..num_outputs`.
    out_ch_for_pidx: Vec<usize>,
    num_outputs: usize,
}

impl DirectDelayDecoupledSoaFastPath {
    fn try_build(
        ctx: &EmitRustContext<'_>,
        layout: &StateLayout,
        cs: &ChunkSchedule,
    ) -> Option<Self> {
        let compiled = ctx.compiled;
        let graph = &compiled.graph;
        if !compiled.midi_usage.is_empty()
            || !graph.taps.is_empty()
            || graph.report.gain_reduction_db.is_some()
            || graph.outputs.len() != ctx.num_outputs
            || ctx.num_outputs == 0
            || ctx.num_outputs > 16
        {
            return None;
        }
        let mut soa_group: Option<&SoaLaneGroup> = None;
        for st in &cs.stages {
            if soa_group.is_some() {
                // No post-stages after the single SoA stage.
                return None;
            }
            match st {
                LoopStage::StatelessChunk { .. } => {}
                LoopStage::SoaLanes { group, .. } => {
                    soa_group = Some(group);
                }
                _ => return None,
            }
        }
        let group = soa_group?;
        let plan = SoaStagePlan::build(ctx, layout, 0, group);
        if !plan.can_delay_decouple_time_vec(graph, layout) {
            return None;
        }

        let mut in_resolved: Vec<(usize, Option<f64>)> = Vec::with_capacity(plan.in_slices.len());
        let mut in_scales: Vec<Option<f64>> = Vec::with_capacity(plan.in_slices.len());
        for &src in &plan.in_slices {
            let resolved = match src {
                SoaSampleSrc::Input(ch) => (ch, None),
                SoaSampleSrc::Midi(_) => return None,
                SoaSampleSrc::Scratch(sc_i) => {
                    let sid = cs.scratch_nodes[sc_i];
                    match *graph.node(sid) {
                        SigNode::Input(ch) => (ch, None),
                        SigNode::Binary(BinaryOp::Mul, a, b) => {
                            match (graph.node(a), graph.node(b)) {
                                (SigNode::Input(ch), SigNode::Const(c)) => (*ch, Some(*c)),
                                (SigNode::Const(c), SigNode::Input(ch)) => (*ch, Some(*c)),
                                _ => return None,
                            }
                        }
                        _ => return None,
                    }
                }
            };
            in_resolved.push(resolved);
            in_scales.push(resolved.1);
        }

        if plan.out_scratches.len() != ctx.num_outputs {
            return None;
        }
        let mut sc_to_out_ch: HashMap<usize, usize> = HashMap::new();
        for (ch, &out_sid) in graph.outputs.iter().enumerate() {
            let &sc_i = layout.scratch_index.get(&out_sid)?;
            if sc_to_out_ch.insert(sc_i, ch).is_some() {
                return None;
            }
        }
        let mut out_ch_for_pidx: Vec<usize> = Vec::with_capacity(ctx.num_outputs);
        let mut seen_out = vec![false; ctx.num_outputs];
        for &(_, _, sc_i) in &plan.out_scratches {
            let &ch = sc_to_out_ch.get(&sc_i)?;
            if seen_out[ch] {
                return None;
            }
            seen_out[ch] = true;
            out_ch_for_pidx.push(ch);
        }
        if !seen_out.iter().all(|&b| b) {
            return None;
        }

        Some(Self {
            plan,
            in_resolved,
            in_scales,
            out_ch_for_pidx,
            num_outputs: ctx.num_outputs,
        })
    }

    fn emit_helper_fn(&self, ctx: &EmitRustContext<'_>, layout: &StateLayout, out: &mut String) {
        self.plan.emit_helper_fn_inner(
            ctx,
            layout,
            "gedk_soa_dd_direct_0",
            Some(&self.in_scales),
            out,
        );
    }

    fn emit_block_fast_path(&self, graph: &SignalGraph, layout: &StateLayout, out: &mut String) {
        let req_in = self
            .in_resolved
            .iter()
            .map(|&(ch, _)| ch + 1)
            .max()
            .unwrap_or(0);
        let num_out = self.num_outputs;
        if req_in > 0 {
            let _ = writeln!(
                out,
                "        if inputs.len() >= {req_in} && outputs.len() >= {num_out} {{"
            );
        } else {
            let _ = writeln!(out, "        if outputs.len() >= {num_out} {{");
        }
        self.plan
            .emit_block_prologue_indented(graph, layout, "            ", out);
        let mut pat = String::from("[");
        for c in 0..num_out {
            if c > 0 {
                pat.push_str(", ");
            }
            let _ = write!(pat, "__ddd_out_{c}");
        }
        pat.push_str(", ..]");
        let _ = writeln!(
            out,
            "            let {pat} = outputs else {{ unreachable!() }};"
        );
        let g = self.plan.g_idx;
        let mut args: Vec<String> = vec!["num_frames".to_string()];
        if !self.plan.scalar_invs.is_empty() {
            args.push(format!("&__soa_ks_{g}"));
        }
        if !self.plan.vec_invs.is_empty() {
            args.push(format!("&__soa_kv_{g}"));
        }
        if !self.plan.grp.lane_rec_states.is_empty() {
            args.push(format!("&mut __soa_rec_{g}"));
        }
        for (d_idx, st) in self.plan.delay_storages.iter().enumerate() {
            if matches!(st, DelayStorage::RingBuffer { .. })
                && let Some((owner_d, _, _)) = self.plan.ring_owners[d_idx]
                && owner_d == d_idx
            {
                args.push(format!("&mut self.del_soa_{g}_{d_idx}"));
                args.push(format!("&mut self.del_soa_{g}_{d_idx}_iota"));
            }
        }
        for &(in_ch, _) in &self.in_resolved {
            args.push(format!("&inputs[{in_ch}][..num_frames]"));
        }
        for &out_ch in &self.out_ch_for_pidx {
            args.push(format!("&mut __ddd_out_{out_ch}[..num_frames]"));
        }
        let _ = writeln!(
            out,
            "            gedk_soa_dd_direct_0({});",
            args.join(", ")
        );
        self.plan.emit_block_epilogue_indented("            ", out);
        out.push_str("            return;\n");
        out.push_str("        }\n");
    }
}

/// Whole-block direct `LinearStateSpace` fast path (zero chunk staging, zero scratch copies).
struct DirectLssFastPath {
    k: usize,
    n_rec: usize,
    base_invariants: Vec<Vec<SigId>>,
    pool: LssCoeffPool,
    mat_m: Vec<Vec<LssCoeffRef>>,
    vec_b: Vec<LssCoeffRef>,
    bias_r: Vec<LssCoeffRef>,
    out_form: LssOutputCodegen,
    /// Maps each output channel `0..k` to its SoA lane index `l`.
    out_lane_order: Vec<usize>,
    /// Deduplicated input channels required, plus per-lane index into `unique_in_chs`.
    unique_in_chs: Vec<usize>,
    lane_in_slot: Option<Vec<usize>>,
}

impl DirectLssFastPath {
    fn try_build(
        ctx: &EmitRustContext<'_>,
        _layout: &StateLayout,
        cs: &ChunkSchedule,
    ) -> Option<Self> {
        let compiled = ctx.compiled;
        let graph = &compiled.graph;
        if !compiled.midi_usage.is_empty()
            || !graph.taps.is_empty()
            || graph.report.gain_reduction_db.is_some()
        {
            return None;
        }
        // Locate the single non-trivial stage (ignoring leaf-only `Input` `StatelessChunk`s).
        let mut soa_group: Option<&SoaLaneGroup> = None;
        for st in &cs.stages {
            match st {
                LoopStage::StatelessChunk { nodes }
                    if nodes.iter().all(|&sid| {
                        matches!(graph.node(sid), SigNode::Input(_) | SigNode::Const(_))
                    }) => {}
                LoopStage::SoaLanes { group, .. } if soa_group.is_none() => {
                    soa_group = Some(group);
                }
                _ => return None,
            }
        }
        let group = soa_group?;
        let lss = group.linear_ss.as_ref()?;
        let (out_form_ir, post_roots) = lss.fused_output.as_ref()?;
        let k = group.width;
        if graph.outputs.len() != k || post_roots.len() != k {
            return None;
        }
        let mut out_lane_order = Vec::with_capacity(k);
        let mut seen_lane = vec![false; k];
        for &out_sid in &graph.outputs {
            let l = post_roots.iter().position(|&r| r == out_sid)?;
            if seen_lane[l] {
                return None;
            }
            seen_lane[l] = true;
            out_lane_order.push(l);
        }

        let mut unique_in_chs: Vec<usize> = Vec::new();
        let lane_in_slot = if let Some(in_sigs) = &lss.input_sigs {
            let mut slots = Vec::with_capacity(k);
            for &sid in in_sigs {
                let SigNode::Input(ch) = graph.node(sid) else {
                    return None;
                };
                let slot = if let Some(pos) = unique_in_chs.iter().position(|&c| c == *ch) {
                    pos
                } else {
                    let pos = unique_in_chs.len();
                    unique_in_chs.push(*ch);
                    pos
                };
                slots.push(slot);
            }
            Some(slots)
        } else {
            None
        };

        let mut pool = LssCoeffPool::default();
        let mat_m: Vec<Vec<LssCoeffRef>> = lss
            .mat_m
            .iter()
            .map(|row| row.iter().map(|c| pool.intern(c)).collect())
            .collect();
        let vec_b: Vec<LssCoeffRef> = lss.vec_b.iter().map(|c| pool.intern(c)).collect();
        let bias_r: Vec<LssCoeffRef> = lss.bias_r.iter().map(|c| pool.intern(c)).collect();
        let out_form = LssOutputCodegen::from_form(out_form_ir, &mut pool);

        Some(Self {
            k,
            n_rec: group.lane_rec_states.len(),
            base_invariants: lss.base_invariants.clone(),
            pool,
            mat_m,
            vec_b,
            bias_r,
            out_form,
            out_lane_order,
            unique_in_chs,
            lane_in_slot,
        })
    }

    fn emit_block_fast_path(&self, graph: &SignalGraph, layout: &StateLayout, out: &mut String) {
        let k = self.k;
        let req_in = self
            .unique_in_chs
            .iter()
            .copied()
            .max()
            .map_or(0, |c| c + 1);
        if req_in > 0 {
            let _ = writeln!(
                out,
                "        if inputs.len() >= {req_in} && outputs.len() >= {k} {{"
            );
        } else {
            let _ = writeln!(out, "        if outputs.len() >= {k} {{");
        }
        emit_lss_coeff_setup(
            graph,
            layout,
            &self.base_invariants,
            &self.pool,
            "d0",
            k,
            "            ",
            out,
        );
        let rec_inits: Vec<String> = (0..self.n_rec)
            .map(|slot| format!("self.rec_soa_0_{slot}"))
            .collect();
        let _ = writeln!(
            out,
            "            let mut __dlss_rec: [[f64; {k}]; {}] = [{}];",
            self.n_rec,
            rec_inits.join(", ")
        );
        let mut pat = String::from("[");
        for c in 0..k {
            if c > 0 {
                pat.push_str(", ");
            }
            let _ = write!(pat, "__dlss_out_{c}");
        }
        pat.push_str(", ..]");
        let _ = writeln!(
            out,
            "            let {pat} = outputs else {{ unreachable!() }};"
        );
        let mut args: Vec<String> = vec!["num_frames".to_string()];
        if !self.pool.exprs.is_empty() {
            args.push("&__soa_lss_c_d0".to_string());
        }
        args.push("&mut __dlss_rec".to_string());
        for &ch in &self.unique_in_chs {
            args.push(format!("&inputs[{ch}][..num_frames]"));
        }
        for c in 0..k {
            args.push(format!("&mut __dlss_out_{c}[..num_frames]"));
        }
        let _ = writeln!(
            out,
            "            gedk_soa_lss_direct_0({});",
            args.join(", ")
        );
        for slot in 0..self.n_rec {
            let _ = writeln!(
                out,
                "            self.rec_soa_0_{slot} = __dlss_rec[{slot}];"
            );
        }
        out.push_str("            return;\n");
        out.push_str("        }\n");
    }

    fn emit_helper_fn(&self, out: &mut String) {
        let k = self.k;
        let n_rec = self.n_rec;
        let mut params: Vec<String> = vec!["len: usize".to_string()];
        let mut arg_names: Vec<String> = vec!["len".to_string()];
        if !self.pool.exprs.is_empty() {
            params.push(format!("lss_c: &[[f64; {k}]; {}]", self.pool.exprs.len()));
            arg_names.push("lss_c".to_string());
        }
        params.push(format!("rec_states: &mut [[f64; {k}]; {n_rec}]"));
        arg_names.push("rec_states".to_string());
        for idx in 0..self.unique_in_chs.len() {
            params.push(format!("in_s_{idx}: &[f64]"));
            arg_names.push(format!("in_s_{idx}"));
        }
        for c in 0..k {
            params.push(format!("out_s_{c}: &mut [f64]"));
            arg_names.push(format!("out_s_{c}"));
        }
        out.push_str("#[inline(always)]\n#[allow(clippy::too_many_arguments)]\n");
        let _ = writeln!(
            out,
            "fn gedk_soa_lss_direct_0_impl<const HW_FMA: bool>({}) {{",
            params.join(", ")
        );
        out.push_str("    let mut n = len;\n");
        for idx in 0..self.unique_in_chs.len() {
            let _ = writeln!(out, "    n = n.min(in_s_{idx}.len());");
        }
        for c in 0..k {
            let _ = writeln!(out, "    n = n.min(out_s_{c}.len());");
        }
        for idx in 0..self.unique_in_chs.len() {
            let _ = writeln!(out, "    let in_s_{idx} = &in_s_{idx}[..n];");
        }
        for c in 0..k {
            let _ = writeln!(out, "    let out_s_{c} = &mut out_s_{c}[..n];");
        }
        for idx in 0..self.pool.exprs.len() {
            let _ = writeln!(out, "    let lc_{idx} = lss_c[{idx}];");
        }
        for slot in 0..n_rec {
            let _ = writeln!(out, "    let mut r_{slot} = rec_states[{slot}];");
        }
        out.push_str("    for i in 0..n {\n");
        let x_expr = if let Some(slots) = &self.lane_in_slot {
            if self.unique_in_chs.len() == 1 {
                out.push_str("        let xs = in_s_0[i];\n");
                Some("xs")
            } else {
                let elems: Vec<String> = slots.iter().map(|&s| format!("in_s_{s}[i]")).collect();
                let _ = writeln!(out, "        let xv: [f64; {k}] = [{}];", elems.join(", "));
                Some("xv[l]")
            }
        } else {
            None
        };
        for slot in 0..n_rec {
            let _ = writeln!(out, "        let mut nr_{slot} = [0.0_f64; {k}];");
        }
        let _ = writeln!(out, "        let mut yv = [0.0_f64; {k}];");
        let _ = writeln!(out, "        for l in 0..{k} {{");
        for row in 0..n_rec {
            let bias_opt = lss_coeff_lane_expr(self.bias_r[row], "l");
            let bx_opt = if let Some(xe) = x_expr
                && !matches!(self.vec_b[row], LssCoeffRef::Zero)
            {
                let bxe = emit_lss_affine_rs(&[(self.vec_b[row], xe.to_string())], bias_opt, "l");
                let _ = writeln!(out, "            let bx_{row} = {bxe};");
                Some(format!("bx_{row}"))
            } else {
                bias_opt
            };
            let terms: Vec<(LssCoeffRef, String)> = (0..n_rec)
                .map(|col| (self.mat_m[row][col], format!("r_{col}[l]")))
                .collect();
            let nr_expr = emit_lss_affine_rs(&terms, bx_opt, "l");
            let _ = writeln!(out, "            nr_{row}[l] = {nr_expr};");
        }
        let y_expr = emit_lss_output_expr(&self.out_form, n_rec, x_expr, "l");
        let _ = writeln!(out, "            yv[l] = {y_expr};");
        out.push_str("        }\n");
        for slot in 0..n_rec {
            let _ = writeln!(out, "        r_{slot} = nr_{slot};");
        }
        for (c, &l) in self.out_lane_order.iter().enumerate() {
            let _ = writeln!(out, "        out_s_{c}[i] = yv[{l}];");
        }
        out.push_str("    }\n");
        for slot in 0..n_rec {
            let _ = writeln!(out, "    rec_states[{slot}] = r_{slot};");
        }
        out.push_str("}\n\n");
        emit_x86_fma_dispatch_fn(
            "gedk_soa_lss_direct_0",
            "gedk_soa_lss_direct_0_impl",
            &params,
            &arg_names,
            out,
        );
    }
}

struct LssCodegenPlan {
    base_invariants: Vec<Vec<SigId>>,
    pool: LssCoeffPool,
    mat_m: Vec<Vec<LssCoeffRef>>,
    vec_b: Vec<LssCoeffRef>,
    bias_r: Vec<LssCoeffRef>,
    x_op: Option<SoaOperand>,
    fused_output: Option<LssOutputCodegen>,
    step_outputs: HashMap<usize, LssOutputCodegen>,
}

#[derive(Debug, Clone)]
struct SoaFmaPlan {
    a: SoaOperand,
    b: SoaOperand,
    c: SoaOperand,
    neg_a: bool,
    neg_c: bool,
}

/// Precomputed lowering plan for one isolated, spill-free `#[inline(never)]` `SoaLanes` stage.
struct SoaStagePlan {
    g_idx: usize,
    k: usize,
    grp: SoaLaneGroup,
    const_vecs: Vec<Vec<f64>>,
    scalar_invs: Vec<SigId>,
    vec_invs: Vec<Vec<SigId>>,
    in_slices: Vec<SoaSampleSrc>,
    sample_scalars: Vec<usize>,
    sample_vecs: Vec<Vec<SoaSampleLane>>,
    step_ops: Vec<Vec<SoaOperand>>,
    rec_next_ops: Vec<SoaOperand>,
    /// Escaping scratch outputs `(step_or_zero, lane, scratch_idx)`.
    out_scratches: Vec<(usize, usize, usize)>,
    /// Unique `RdTable` indices read inside this stage.
    tables: Vec<usize>,
    /// Delay plans aligned with `grp.lane_delays`.
    delay_storages: Vec<DelayStorage>,
    /// Shared ring-buffer ownership aligned with `grp.lane_delays`:
    /// `Some((owner_d_idx, cap, mask))` for `RingBuffer` slots, `None` otherwise.
    ring_owners: Vec<Option<(usize, usize, usize)>>,
    /// Single-use comparison steps fused directly into `Select` (`0 ULP` bit-exact).
    fused_cmp_steps: HashSet<usize>,
    /// Single-use FMA fusions (`FastMath` mode only, non-LSS).
    fused_fmas: HashMap<usize, SoaFmaPlan>,
    fused_fma_muls: HashSet<usize>,
    /// Normalized Linear State-Space lowering plan (`FastMath` mode only).
    lss_plan: Option<LssCodegenPlan>,
}

impl SoaStagePlan {
    fn build(
        ctx: &EmitRustContext<'_>,
        layout: &StateLayout,
        g_idx: usize,
        grp: &SoaLaneGroup,
    ) -> Self {
        let graph = &ctx.compiled.graph;
        let k = grp.width;
        let n_steps = grp.lane_nodes[0].len();

        let mut lane_step_map: Vec<HashMap<SigId, usize>> = Vec::with_capacity(k);
        for lane in grp.lane_nodes.iter().take(k) {
            let mut m = HashMap::with_capacity(n_steps);
            for (step, &sid) in lane.iter().enumerate() {
                m.insert(sid, step);
            }
            lane_step_map.push(m);
        }

        let mut const_vecs: Vec<Vec<f64>> = Vec::new();
        let mut const_vec_map: HashMap<Vec<u64>, usize> = HashMap::new();
        let mut scalar_invs: Vec<SigId> = Vec::new();
        let mut scalar_inv_map: HashMap<SigId, usize> = HashMap::new();
        let mut vec_invs: Vec<Vec<SigId>> = Vec::new();
        let mut vec_inv_map: HashMap<Vec<SigId>, usize> = HashMap::new();
        let mut in_slices: Vec<SoaSampleSrc> = Vec::new();
        let mut in_slice_map: HashMap<SoaSampleSrc, usize> = HashMap::new();
        let mut sample_scalars: Vec<usize> = Vec::new();
        let mut sample_scalar_map: HashMap<usize, usize> = HashMap::new();
        let mut sample_vecs: Vec<Vec<SoaSampleLane>> = Vec::new();
        let mut sample_vec_map: HashMap<Vec<SigId>, usize> = HashMap::new();

        let register_slice = |src: SoaSampleSrc,
                              in_slices: &mut Vec<SoaSampleSrc>,
                              in_slice_map: &mut HashMap<SoaSampleSrc, usize>|
         -> usize {
            if let Some(&idx) = in_slice_map.get(&src) {
                return idx;
            }
            let idx = in_slices.len();
            in_slices.push(src);
            in_slice_map.insert(src, idx);
            idx
        };

        let register_scalar_inv = |sid: SigId,
                                   scalar_invs: &mut Vec<SigId>,
                                   scalar_inv_map: &mut HashMap<SigId, usize>|
         -> usize {
            if let Some(&idx) = scalar_inv_map.get(&sid) {
                return idx;
            }
            let idx = scalar_invs.len();
            scalar_invs.push(sid);
            scalar_inv_map.insert(sid, idx);
            idx
        };

        let mu = &ctx.compiled.midi_usage;
        let sample_src_for = |sid: SigId| -> Option<SoaSampleSrc> {
            if let SigNode::Input(ch) = graph.node(sid) {
                Some(SoaSampleSrc::Input(*ch))
            } else if let SigNode::Midi(sig) = graph.node(sid) {
                let m_i = mu
                    .signal_slot(*sig)
                    .expect("MIDI signal registered in distinct_signals");
                Some(SoaSampleSrc::Midi(m_i))
            } else {
                layout
                    .scratch_index
                    .get(&sid)
                    .copied()
                    .map(SoaSampleSrc::Scratch)
            }
        };

        let mut resolve_aligned_op = |ops: Vec<SigId>| -> SoaOperand {
            if let Some(&step0) = lane_step_map[0].get(&ops[0])
                && (1..k).all(|l| lane_step_map[l].get(&ops[l]) == Some(&step0))
            {
                return SoaOperand::Step(step0);
            }

            let is_sample = ops.iter().any(|&s| ctx.compiled.rates[s.0] == Rate::Sample);
            if is_sample {
                if ops.iter().all(|&s| s == ops[0])
                    && let Some(src) = sample_src_for(ops[0])
                {
                    let sl = register_slice(src, &mut in_slices, &mut in_slice_map);
                    if let Some(&idx) = sample_scalar_map.get(&sl) {
                        return SoaOperand::SampleScalar(idx);
                    }
                    let idx = sample_scalars.len();
                    sample_scalars.push(sl);
                    sample_scalar_map.insert(sl, idx);
                    return SoaOperand::SampleScalar(idx);
                }
                if let Some(&idx) = sample_vec_map.get(&ops) {
                    return SoaOperand::SampleVec(idx);
                }
                let lanes: Vec<SoaSampleLane> = ops
                    .iter()
                    .map(|&s| {
                        if let Some(src) = sample_src_for(s) {
                            SoaSampleLane::Slice(register_slice(
                                src,
                                &mut in_slices,
                                &mut in_slice_map,
                            ))
                        } else if let SigNode::Const(v) = graph.node(s) {
                            SoaSampleLane::Const(*v)
                        } else {
                            SoaSampleLane::ScalarInv(register_scalar_inv(
                                s,
                                &mut scalar_invs,
                                &mut scalar_inv_map,
                            ))
                        }
                    })
                    .collect();
                let idx = sample_vecs.len();
                sample_vecs.push(lanes);
                sample_vec_map.insert(ops, idx);
                return SoaOperand::SampleVec(idx);
            }

            // All lanes are invariant (Const / Init / Block).
            if ops
                .iter()
                .all(|&s| matches!(graph.node(s), SigNode::Const(_)))
            {
                let vals: Vec<f64> = ops
                    .iter()
                    .map(|&s| match graph.node(s) {
                        SigNode::Const(v) => *v,
                        _ => unreachable!(),
                    })
                    .collect();
                if vals.iter().all(|v| v.to_bits() == vals[0].to_bits()) {
                    return SoaOperand::ConstScalar(vals[0]);
                }
                let bits_key: Vec<u64> = vals.iter().map(|v| v.to_bits()).collect();
                if let Some(&idx) = const_vec_map.get(&bits_key) {
                    return SoaOperand::ConstVec(idx);
                }
                let idx = const_vecs.len();
                const_vecs.push(vals);
                const_vec_map.insert(bits_key, idx);
                return SoaOperand::ConstVec(idx);
            }

            if ops.iter().all(|&s| s == ops[0]) {
                let idx = register_scalar_inv(ops[0], &mut scalar_invs, &mut scalar_inv_map);
                return SoaOperand::ScalarInv(idx);
            }

            if let Some(&idx) = vec_inv_map.get(&ops) {
                return SoaOperand::VecInv(idx);
            }
            let idx = vec_invs.len();
            vec_invs.push(ops.clone());
            vec_inv_map.insert(ops, idx);
            SoaOperand::VecInv(idx)
        };

        // Dedicated fast-path build when `grp.linear_ss` is active (`FastMath` mode):
        // bypass unused raw body steps/invariants and only materialize the LSS coefficients + input `x`.
        if let Some(lss) = &grp.linear_ss {
            let x_op = lss
                .input_sigs
                .as_ref()
                .map(|sigs| resolve_aligned_op(sigs.clone()));
            let mut pool = LssCoeffPool::default();
            let mat_m: Vec<Vec<LssCoeffRef>> = lss
                .mat_m
                .iter()
                .map(|row| row.iter().map(|c| pool.intern(c)).collect())
                .collect();
            let vec_b: Vec<LssCoeffRef> = lss.vec_b.iter().map(|c| pool.intern(c)).collect();
            let bias_r: Vec<LssCoeffRef> = lss.bias_r.iter().map(|c| pool.intern(c)).collect();
            let fused_output = lss
                .fused_output
                .as_ref()
                .map(|(form, _)| LssOutputCodegen::from_form(form, &mut pool));
            let mut step_outputs = HashMap::new();
            for (step, form) in &lss.step_outputs {
                step_outputs.insert(*step, LssOutputCodegen::from_form(form, &mut pool));
            }
            let mut out_scratches: Vec<(usize, usize, usize)> = Vec::new();
            if let Some((_, post_roots)) = &lss.fused_output {
                for (l, &sid) in post_roots.iter().enumerate() {
                    if let Some(&sc_i) = layout.scratch_index.get(&sid) {
                        out_scratches.push((0, l, sc_i));
                    }
                }
            } else {
                for step in 0..n_steps {
                    for (l, lane) in grp.lane_nodes.iter().enumerate().take(k) {
                        let sid = lane[step];
                        if let Some(&sc_i) = layout.scratch_index.get(&sid) {
                            out_scratches.push((step, l, sc_i));
                        }
                    }
                }
            }
            let mut rec_next_ops: Vec<SoaOperand> = Vec::with_capacity(grp.lane_rec_states.len());
            for slot in &grp.lane_rec_states {
                let nexts: Vec<SigId> = slot
                    .iter()
                    .map(|&(rg_id, rl)| graph.rec_groups[rg_id.0].next[rl])
                    .collect();
                rec_next_ops.push(resolve_aligned_op(nexts));
            }
            return Self {
                g_idx,
                k,
                grp: grp.clone(),
                const_vecs,
                scalar_invs,
                vec_invs,
                in_slices,
                sample_scalars,
                sample_vecs,
                step_ops: Vec::new(),
                rec_next_ops,
                out_scratches,
                tables: Vec::new(),
                delay_storages: Vec::new(),
                ring_owners: Vec::new(),
                fused_cmp_steps: HashSet::new(),
                fused_fmas: HashMap::new(),
                fused_fma_muls: HashSet::new(),
                lss_plan: Some(LssCodegenPlan {
                    base_invariants: lss.base_invariants.clone(),
                    pool,
                    mat_m,
                    vec_b,
                    bias_r,
                    x_op,
                    fused_output,
                    step_outputs,
                }),
            };
        }

        let mut step_ops: Vec<Vec<SoaOperand>> = Vec::with_capacity(n_steps);
        let mut table_set: HashSet<usize> = HashSet::new();
        for step in 0..n_steps {
            let s0 = grp.lane_nodes[0][step];
            let ops = match graph.node(s0) {
                SigNode::Unary(_, _) | SigNode::Math1(_, _) => {
                    let a: Vec<SigId> = (0..k)
                        .map(|l| match graph.node(grp.lane_nodes[l][step]) {
                            SigNode::Unary(_, a) | SigNode::Math1(_, a) => *a,
                            _ => unreachable!(),
                        })
                        .collect();
                    vec![resolve_aligned_op(a)]
                }
                SigNode::RdTable { table, .. } => {
                    table_set.insert(*table);
                    let a: Vec<SigId> = (0..k)
                        .map(|l| match graph.node(grp.lane_nodes[l][step]) {
                            SigNode::RdTable { index: a, .. } => *a,
                            _ => unreachable!(),
                        })
                        .collect();
                    vec![resolve_aligned_op(a)]
                }
                SigNode::Binary(_, _, _) | SigNode::Math2(_, _, _) | SigNode::AudioTable { .. } => {
                    let a: Vec<SigId> = (0..k)
                        .map(|l| match graph.node(grp.lane_nodes[l][step]) {
                            SigNode::Binary(_, a, _)
                            | SigNode::Math2(_, a, _)
                            | SigNode::AudioTable { frame: a, .. } => *a,
                            _ => unreachable!(),
                        })
                        .collect();
                    let b: Vec<SigId> = (0..k)
                        .map(|l| match graph.node(grp.lane_nodes[l][step]) {
                            SigNode::Binary(_, _, b)
                            | SigNode::Math2(_, _, b)
                            | SigNode::AudioTable { channel: b, .. } => *b,
                            _ => unreachable!(),
                        })
                        .collect();
                    vec![resolve_aligned_op(a), resolve_aligned_op(b)]
                }
                SigNode::Select { .. } => {
                    let c: Vec<SigId> = (0..k)
                        .map(|l| match graph.node(grp.lane_nodes[l][step]) {
                            SigNode::Select { cond, .. } => *cond,
                            _ => unreachable!(),
                        })
                        .collect();
                    let t: Vec<SigId> = (0..k)
                        .map(|l| match graph.node(grp.lane_nodes[l][step]) {
                            SigNode::Select { when_true, .. } => *when_true,
                            _ => unreachable!(),
                        })
                        .collect();
                    let f: Vec<SigId> = (0..k)
                        .map(|l| match graph.node(grp.lane_nodes[l][step]) {
                            SigNode::Select { when_false, .. } => *when_false,
                            _ => unreachable!(),
                        })
                        .collect();
                    vec![
                        resolve_aligned_op(c),
                        resolve_aligned_op(t),
                        resolve_aligned_op(f),
                    ]
                }
                SigNode::Delay { .. } => {
                    let inp: Vec<SigId> = (0..k)
                        .map(|l| match graph.node(grp.lane_nodes[l][step]) {
                            SigNode::Delay { input, .. } => *input,
                            _ => unreachable!(),
                        })
                        .collect();
                    let del: Vec<SigId> = (0..k)
                        .map(|l| match graph.node(grp.lane_nodes[l][step]) {
                            SigNode::Delay { delay, .. } => *delay,
                            _ => unreachable!(),
                        })
                        .collect();
                    vec![resolve_aligned_op(inp), resolve_aligned_op(del)]
                }
                SigNode::RecPrev { .. } => Vec::new(),
                _ => Vec::new(),
            };
            step_ops.push(ops);
        }

        let mut rec_next_ops: Vec<SoaOperand> = Vec::with_capacity(grp.lane_rec_states.len());
        for slot in &grp.lane_rec_states {
            let nexts: Vec<SigId> = slot
                .iter()
                .map(|&(rg_id, rl)| graph.rec_groups[rg_id.0].next[rl])
                .collect();
            rec_next_ops.push(resolve_aligned_op(nexts));
        }

        let mut out_scratches: Vec<(usize, usize, usize)> = Vec::new();
        for step in 0..n_steps {
            for (l, lane) in grp.lane_nodes.iter().enumerate().take(k) {
                let sid = lane[step];
                if let Some(&sc_i) = layout.scratch_index.get(&sid) {
                    out_scratches.push((step, l, sc_i));
                }
            }
        }

        let mut tables: Vec<usize> = table_set.into_iter().collect();
        tables.sort_unstable();

        let delay_storages: Vec<DelayStorage> = grp
            .lane_delays
            .iter()
            .map(|d_nodes| layout.delay_plans[&d_nodes[0]].storage)
            .collect();
        let ring_owners: Vec<Option<(usize, usize, usize)>> = (0..grp.lane_delays.len())
            .map(|d_idx| layout.soa_ring_storage(g_idx, d_idx))
            .collect();

        // Count internal step uses to identify single-use comparisons fusable into `Select` (0 ULP).
        let mut step_uses = vec![0usize; n_steps];
        for ops in &step_ops {
            for op in ops {
                if let SoaOperand::Step(s) = *op {
                    step_uses[s] += 1;
                }
            }
        }
        for op in &rec_next_ops {
            if let SoaOperand::Step(s) = *op {
                step_uses[s] += 1;
            }
        }
        for &(step, _, _) in &out_scratches {
            step_uses[step] += 1;
        }
        let mut fused_cmp_steps = HashSet::new();
        for step in 0..n_steps {
            if matches!(graph.node(grp.lane_nodes[0][step]), SigNode::Select { .. })
                && let SoaOperand::Step(c_step) = step_ops[step][0]
                && step_uses[c_step] == 1
                && let SigNode::Binary(op, _, _) = graph.node(grp.lane_nodes[0][c_step])
                && cmp_op_rs(*op).is_some()
            {
                fused_cmp_steps.insert(c_step);
            }
        }

        let mut fused_fmas: HashMap<usize, SoaFmaPlan> = HashMap::new();
        let mut fused_fma_muls: HashSet<usize> = HashSet::new();
        if ctx.compiled.fast_math {
            for step in 0..n_steps {
                let is_fusable_mul = |op: &SoaOperand,
                                      consumed: &HashSet<usize>|
                 -> Option<(usize, SoaOperand, SoaOperand)> {
                    if let SoaOperand::Step(m) = *op
                        && step_uses[m] == 1
                        && !consumed.contains(&m)
                        && matches!(
                            graph.node(grp.lane_nodes[0][m]),
                            SigNode::Binary(BinaryOp::Mul, _, _)
                        )
                    {
                        return Some((m, step_ops[m][0].clone(), step_ops[m][1].clone()));
                    }
                    None
                };
                match graph.node(grp.lane_nodes[0][step]) {
                    SigNode::Binary(BinaryOp::Add, _, _) => {
                        if let Some((m, a, b)) = is_fusable_mul(&step_ops[step][1], &fused_fma_muls)
                        {
                            fused_fma_muls.insert(m);
                            fused_fmas.insert(
                                step,
                                SoaFmaPlan {
                                    a,
                                    b,
                                    c: step_ops[step][0].clone(),
                                    neg_a: false,
                                    neg_c: false,
                                },
                            );
                        } else if let Some((m, a, b)) =
                            is_fusable_mul(&step_ops[step][0], &fused_fma_muls)
                        {
                            fused_fma_muls.insert(m);
                            fused_fmas.insert(
                                step,
                                SoaFmaPlan {
                                    a,
                                    b,
                                    c: step_ops[step][1].clone(),
                                    neg_a: false,
                                    neg_c: false,
                                },
                            );
                        }
                    }
                    SigNode::Binary(BinaryOp::Sub, _, _) => {
                        if let Some((m, a, b)) = is_fusable_mul(&step_ops[step][0], &fused_fma_muls)
                        {
                            fused_fma_muls.insert(m);
                            fused_fmas.insert(
                                step,
                                SoaFmaPlan {
                                    a,
                                    b,
                                    c: step_ops[step][1].clone(),
                                    neg_a: false,
                                    neg_c: true,
                                },
                            );
                        } else if let Some((m, a, b)) =
                            is_fusable_mul(&step_ops[step][1], &fused_fma_muls)
                        {
                            fused_fma_muls.insert(m);
                            fused_fmas.insert(
                                step,
                                SoaFmaPlan {
                                    a,
                                    b,
                                    c: step_ops[step][0].clone(),
                                    neg_a: true,
                                    neg_c: false,
                                },
                            );
                        }
                    }
                    _ => {}
                }
            }
        }

        Self {
            g_idx,
            k,
            grp: grp.clone(),
            const_vecs,
            scalar_invs,
            vec_invs,
            in_slices,
            sample_scalars,
            sample_vecs,
            step_ops,
            rec_next_ops,
            out_scratches,
            tables,
            delay_storages,
            ring_owners,
            fused_cmp_steps,
            fused_fmas,
            fused_fma_muls,
            lss_plan: None,
        }
    }

    /// Emits hoisted invariants and `rec_soa` state registers ONCE before `while base < num_frames`.
    fn emit_block_prologue(&self, graph: &SignalGraph, layout: &StateLayout, out: &mut String) {
        self.emit_block_prologue_indented(graph, layout, "        ", out);
    }

    fn emit_block_prologue_indented(
        &self,
        graph: &SignalGraph,
        layout: &StateLayout,
        indent: &str,
        out: &mut String,
    ) {
        let g = self.g_idx;
        let k = self.k;
        if !self.scalar_invs.is_empty() {
            let elems: Vec<String> = self
                .scalar_invs
                .iter()
                .map(|&s| operand_ref(graph, s, layout, None))
                .collect();
            let _ = writeln!(
                out,
                "{indent}let __soa_ks_{g}: [f64; {}] = [{}];",
                self.scalar_invs.len(),
                elems.join(", ")
            );
        }
        if !self.vec_invs.is_empty() {
            let vecs: Vec<String> = self
                .vec_invs
                .iter()
                .map(|ops| {
                    let elems: Vec<String> = ops
                        .iter()
                        .map(|&s| operand_ref(graph, s, layout, None))
                        .collect();
                    format!("[{}]", elems.join(", "))
                })
                .collect();
            let _ = writeln!(
                out,
                "{indent}let __soa_kv_{g}: [[f64; {k}]; {}] = [{}];",
                self.vec_invs.len(),
                vecs.join(", ")
            );
        }
        if let Some(lss) = &self.lss_plan {
            let tag = g.to_string();
            emit_lss_coeff_setup(
                graph,
                layout,
                &lss.base_invariants,
                &lss.pool,
                &tag,
                k,
                indent,
                out,
            );
        }
        let n_rec = self.grp.lane_rec_states.len();
        if n_rec > 0 {
            let elems: Vec<String> = (0..n_rec)
                .map(|slot| format!("self.rec_soa_{g}_{slot}"))
                .collect();
            let _ = writeln!(
                out,
                "{indent}let mut __soa_rec_{g}: [[f64; {k}]; {n_rec}] = [{}];",
                elems.join(", ")
            );
        }
    }

    /// Writes back hoisted `rec_soa` state registers ONCE after `while base < num_frames`.
    fn emit_block_epilogue(&self, out: &mut String) {
        self.emit_block_epilogue_indented("        ", out);
    }

    fn emit_block_epilogue_indented(&self, indent: &str, out: &mut String) {
        let g = self.g_idx;
        for slot in 0..self.grp.lane_rec_states.len() {
            let _ = writeln!(
                out,
                "{indent}self.rec_soa_{g}_{slot} = __soa_rec_{g}[{slot}];"
            );
        }
    }

    /// Emits the call to `gedk_soa_stage_{g}` inside `while base < num_frames`.
    fn emit_call(
        &self,
        cs: &ChunkSchedule,
        direct_out_by_sc: &HashMap<usize, usize>,
        out: &mut String,
    ) {
        let g = self.g_idx;
        let mut args: Vec<String> = vec!["len".to_string()];
        if !self.scalar_invs.is_empty() {
            args.push(format!("&__soa_ks_{g}"));
        }
        if !self.vec_invs.is_empty() {
            args.push(format!("&__soa_kv_{g}"));
        }
        if let Some(lss) = &self.lss_plan
            && !lss.pool.exprs.is_empty()
        {
            args.push(format!("&__soa_lss_c_{g}"));
        }
        if !self.grp.lane_rec_states.is_empty() {
            args.push(format!("&mut __soa_rec_{g}"));
        }
        for (d_idx, st) in self.delay_storages.iter().enumerate() {
            match st {
                DelayStorage::Zero => {}
                DelayStorage::Scalar1 | DelayStorage::ShiftArray(_) => {
                    args.push(format!("&mut self.del_soa_{g}_{d_idx}"));
                }
                DelayStorage::Scalar2 => {
                    args.push(format!("&mut self.del_soa_{g}_{d_idx}_0"));
                    args.push(format!("&mut self.del_soa_{g}_{d_idx}_1"));
                }
                DelayStorage::RingBuffer { .. } => {
                    if let Some((owner_d, _, _)) = self.ring_owners[d_idx]
                        && owner_d == d_idx
                    {
                        args.push(format!("&mut self.del_soa_{g}_{d_idx}"));
                        args.push(format!("&mut self.del_soa_{g}_{d_idx}_iota"));
                    }
                }
            }
        }
        for &tbl in &self.tables {
            args.push(format!("&self.tbl_{tbl}"));
        }
        for src in &self.in_slices {
            match *src {
                SoaSampleSrc::Input(ch) => args.push(format!("in_{ch}")),
                SoaSampleSrc::Midi(m_i) => {
                    if cs.scratch_on_stack {
                        args.push(format!("&midi_stg_{m_i}[..len]"));
                    } else {
                        args.push(format!("&self.midi_stg_{m_i}[..len]"));
                    }
                }
                SoaSampleSrc::Scratch(sc_i) => {
                    if cs.scratch_on_stack {
                        args.push(format!("&sc_{sc_i}[..len]"));
                    } else {
                        args.push(format!("&self.scratch_{sc_i}[..len]"));
                    }
                }
            }
        }
        for &(_, _, sc_i) in &self.out_scratches {
            if let Some(&dir_ch) = direct_out_by_sc.get(&sc_i) {
                args.push(format!("__out_dir_{dir_ch}"));
            } else if cs.scratch_on_stack {
                args.push(format!("&mut sc_{sc_i}[..len]"));
            } else {
                args.push(format!("&mut self.scratch_{sc_i}[..len]"));
            }
        }
        let _ = writeln!(out, "            gedk_soa_stage_{g}({});", args.join(", "));
    }

    fn operand_lane_expr(&self, op: &SoaOperand, step_prefix: &str, lane_expr: &str) -> String {
        match *op {
            SoaOperand::Step(s) => format!("{step_prefix}_{s}"),
            SoaOperand::ConstScalar(v) => f64_lit(v),
            SoaOperand::ConstVec(idx) => format!("KC_{idx}[{lane_expr}]"),
            SoaOperand::ScalarInv(idx) => format!("ks_{idx}"),
            SoaOperand::VecInv(idx) => format!("kv_{idx}[{lane_expr}]"),
            SoaOperand::SampleScalar(idx) => format!("xs_{idx}"),
            SoaOperand::SampleVec(idx) => format!("xv_{idx}[{lane_expr}]"),
        }
    }

    fn operand_arr_lane_expr(&self, op: &SoaOperand, lane_expr: &str) -> String {
        match *op {
            SoaOperand::Step(s) => format!("sv_{s}[{lane_expr}]"),
            SoaOperand::ConstScalar(v) => f64_lit(v),
            SoaOperand::ConstVec(idx) => format!("KC_{idx}[{lane_expr}]"),
            SoaOperand::ScalarInv(idx) => format!("ks_{idx}"),
            SoaOperand::VecInv(idx) => format!("kv_{idx}[{lane_expr}]"),
            SoaOperand::SampleScalar(idx) => format!("xs_{idx}"),
            SoaOperand::SampleVec(idx) => format!("xv_{idx}[{lane_expr}]"),
        }
    }

    fn emit_step_scalar_expr(
        &self,
        graph: &SignalGraph,
        layout: &StateLayout,
        step: usize,
        op_fn: &dyn Fn(&SoaOperand) -> String,
    ) -> String {
        if let Some(fma) = self.fused_fmas.get(&step) {
            let ea = op_fn(&fma.a);
            let eb = op_fn(&fma.b);
            let ec = op_fn(&fma.c);
            let fc = if fma.neg_c { format!("(-({ec}))") } else { ec };
            if fma.neg_a {
                if let SoaOperand::ConstScalar(va) = fma.a {
                    return format!("gedk_fma::<HW_FMA>({}, {eb}, {fc})", f64_lit(-va));
                }
                if let SoaOperand::ConstScalar(vb) = fma.b {
                    return format!("gedk_fma::<HW_FMA>({ea}, {}, {fc})", f64_lit(-vb));
                }
                return format!("gedk_fma::<HW_FMA>(-({ea}), {eb}, {fc})");
            }
            return format!("gedk_fma::<HW_FMA>({ea}, {eb}, {fc})");
        }
        let s0 = self.grp.lane_nodes[0][step];
        match graph.node(s0) {
            SigNode::Unary(op, _) => emit_unary_rs(*op, &op_fn(&self.step_ops[step][0])),
            SigNode::Binary(op, _, _) => match *op {
                BinaryOp::Div => {
                    let all_nonzero =
                        (0..self.k).all(|l| match graph.node(self.grp.lane_nodes[l][step]) {
                            SigNode::Binary(BinaryOp::Div, _, b) => {
                                layout.proven_nonzero.contains(b)
                            }
                            _ => false,
                        });
                    let ea = op_fn(&self.step_ops[step][0]);
                    let eb = op_fn(&self.step_ops[step][1]);
                    if all_nonzero {
                        format!("({ea} / {eb})")
                    } else {
                        emit_binary_rs(*op, &ea, &eb)
                    }
                }
                BinaryOp::Pow if layout.fast_math => {
                    let ea = op_fn(&self.step_ops[step][0]);
                    let eb = op_fn(&self.step_ops[step][1]);
                    if let SoaOperand::ConstScalar(base) = self.step_ops[step][0]
                        && base > 0.0
                        && base.is_finite()
                    {
                        if base.to_bits() == 1.0_f64.to_bits() {
                            "1.0_f64".to_string()
                        } else {
                            format!(
                                "gedk_exp_faithful_f64::<HW_FMA>(({eb}) * {})",
                                f64_lit(base.ln())
                            )
                        }
                    } else {
                        emit_binary_rs(*op, &ea, &eb)
                    }
                }
                _ => emit_binary_rs(
                    *op,
                    &op_fn(&self.step_ops[step][0]),
                    &op_fn(&self.step_ops[step][1]),
                ),
            },
            SigNode::Math1(f, _) => {
                let all_pos = (0..self.k).all(|l| match graph.node(self.grp.lane_nodes[l][step]) {
                    SigNode::Math1(_, a) => layout.proven_positive.contains(a),
                    _ => false,
                });
                let all_nonneg =
                    (0..self.k).all(|l| match graph.node(self.grp.lane_nodes[l][step]) {
                        SigNode::Math1(_, a) => layout.proven_nonneg.contains(a),
                        _ => false,
                    });
                emit_math1_rs_checked(
                    *f,
                    &op_fn(&self.step_ops[step][0]),
                    layout.fast_math,
                    all_pos,
                    all_nonneg,
                )
            }
            SigNode::Math2(f, _, _) => match *f {
                MathFn2::Pow if layout.fast_math => {
                    let ea = op_fn(&self.step_ops[step][0]);
                    let eb = op_fn(&self.step_ops[step][1]);
                    if let SoaOperand::ConstScalar(base) = self.step_ops[step][0]
                        && base > 0.0
                        && base.is_finite()
                    {
                        if base.to_bits() == 1.0_f64.to_bits() {
                            "1.0_f64".to_string()
                        } else {
                            format!(
                                "gedk_exp_faithful_f64::<HW_FMA>(({eb}) * {})",
                                f64_lit(base.ln())
                            )
                        }
                    } else {
                        emit_math2_rs(*f, &ea, &eb)
                    }
                }
                _ => emit_math2_rs(
                    *f,
                    &op_fn(&self.step_ops[step][0]),
                    &op_fn(&self.step_ops[step][1]),
                ),
            },
            SigNode::Select { .. } => {
                let t = op_fn(&self.step_ops[step][1]);
                let f = op_fn(&self.step_ops[step][2]);
                if let SoaOperand::Step(c_step) = self.step_ops[step][0]
                    && self.fused_cmp_steps.contains(&c_step)
                    && let SigNode::Binary(op, _, _) = graph.node(self.grp.lane_nodes[0][c_step])
                    && let Some(cmp) = cmp_op_rs(*op)
                {
                    let cl = op_fn(&self.step_ops[c_step][0]);
                    let cr = op_fn(&self.step_ops[c_step][1]);
                    format!("(if {cl} {cmp} {cr} {{ {t} }} else {{ {f} }})")
                } else {
                    let c = op_fn(&self.step_ops[step][0]);
                    format!("(if gedk_truthy({c}) {{ {t} }} else {{ {f} }})")
                }
            }
            SigNode::RdTable { table, .. } => {
                let a = op_fn(&self.step_ops[step][0]);
                let size = graph.tables[*table].size;
                let all_elide = (0..self.k).all(|l| {
                    layout
                        .table_node_elide
                        .get(&self.grp.lane_nodes[l][step])
                        .copied()
                        .unwrap_or(false)
                });
                if all_elide {
                    format!("tbl_{table}[f64::trunc({a}) as usize]")
                } else {
                    format!("tbl_{table}[gedk_sat_idx({a}, {})]", size.saturating_sub(1))
                }
            }
            SigNode::AudioTable { asset, .. } => {
                let a = op_fn(&self.step_ops[step][0]);
                let b = op_fn(&self.step_ops[step][1]);
                let (frames, chs) = layout
                    .audio_asset_dims
                    .get(*asset)
                    .copied()
                    .unwrap_or((0, 0));
                if frames == 0 || chs == 0 {
                    "0.0_f64".to_string()
                } else {
                    format!(
                        "gedk_audio_read(GEDK_ASSET_{asset}, {frames}usize, {chs}usize, {a}, {b})"
                    )
                }
            }
            _ => "0.0_f64".to_string(),
        }
    }

    /// Checks whether a delay-free stage containing scalar libm calls (`sin`, `exp`, etc.) can run
    /// cleanly lane-by-lane via a single compact `gedk_soa_lane_{g}` helper (eliminating K-lane
    /// register spills across libm ABI calls while remaining 100% 0-ULP bit-identical!).
    fn per_lane_libm_steps(&self, graph: &SignalGraph, fast_math: bool) -> Option<Vec<usize>> {
        if !self.grp.lane_delays.is_empty() {
            return None;
        }
        let has_libm = self.grp.lane_nodes[0]
            .iter()
            .any(|&sid| node_is_libm_call(graph, sid, fast_math));
        if !has_libm {
            return None;
        }
        // Ensure every sample_vec consists purely of slice lanes (no mixed const/inv).
        if self.sample_vecs.iter().any(|lanes| {
            lanes
                .iter()
                .any(|sl| !matches!(sl, SoaSampleLane::Slice(_)))
        }) {
            return None;
        }
        // Ensure every lane escapes the exact same ordered list of step indices.
        let mut by_lane: Vec<Vec<usize>> = vec![Vec::new(); self.k];
        for &(step, l, _) in &self.out_scratches {
            by_lane[l].push(step);
        }
        let first = &by_lane[0];
        if by_lane.iter().all(|v| v == first) {
            Some(first.clone())
        } else {
            None
        }
    }

    fn can_delay_decouple_time_vec(&self, graph: &SignalGraph, layout: &StateLayout) -> bool {
        let mut hoisted = HashSet::new();
        for step in 0..self.grp.lane_nodes[0].len() {
            let s0 = self.grp.lane_nodes[0][step];
            if matches!(graph.node(s0), SigNode::Delay { .. })
                && layout.delay_plans[&s0].storage != DelayStorage::Zero
                && matches!(
                    self.step_ops[step][1],
                    SoaOperand::ConstScalar(_)
                        | SoaOperand::ConstVec(_)
                        | SoaOperand::ScalarInv(_)
                        | SoaOperand::VecInv(_)
                )
            {
                hoisted.insert(step);
            }
        }
        let mut sink = String::new();
        self.try_emit_delay_decoupled_time_vec(graph, layout, &hoisted, None, &mut sink)
    }

    /// Pass E2: Delay-Decoupled Per-Lane Time-Vectorization (`0 ULP` bit-exact!).
    /// When a `SoaLanes` stage has 1 shared `RingBuffer` owner fed by a `DelayFed` `RecPrev` slot
    /// and all other `RecPrev` slots are `PureShift1` (their `next` depends only on ring reads,
    /// inputs, and invariants — e.g. Karplus-Strong fractional-delay waveguide), each lane runs in
    /// contiguous non-wrapping sub-blocks of `m <= d_min` samples with unit-stride ring slices,
    /// unlocking full 8-wide AVX-512 time-vectorization (e.g. `vdivpd zmm`) across `t in 0..m`!
    fn try_emit_delay_decoupled_time_vec(
        &self,
        graph: &SignalGraph,
        layout: &StateLayout,
        hoisted_delay_steps: &HashSet<usize>,
        in_scales: Option<&[Option<f64>]>,
        out: &mut String,
    ) -> bool {
        if self.grp.lane_delays.is_empty()
            || self.lss_plan.is_some()
            || !self.tables.is_empty()
            || self.grp.lane_rec_states.is_empty()
        {
            return false;
        }
        // Every sample_vec must consist purely of slice lanes so per-lane loops read `&[f64]`.
        if self.sample_vecs.iter().any(|lanes| {
            lanes
                .iter()
                .any(|sl| !matches!(sl, SoaSampleLane::Slice(_)))
        }) {
            return false;
        }
        // Require all delays to be RingBuffers sharing ONE single ring owner.
        let mut single_owner: Option<(usize, usize, usize)> = None;
        for (d_idx, st) in self.delay_storages.iter().enumerate() {
            if !matches!(*st, DelayStorage::RingBuffer { .. }) {
                return false;
            }
            let Some(ro) = self.ring_owners[d_idx] else {
                return false;
            };
            match single_owner {
                None => single_owner = Some(ro),
                Some(prev) if prev.0 == ro.0 => {}
                Some(_) => return false,
            }
        }
        let Some((owner_d, cap, mask)) = single_owner else {
            return false;
        };

        let n_steps = self.grp.lane_nodes[0].len();
        let n_rec = self.grp.lane_rec_states.len();
        let k = self.k;

        // Map RecPrev steps -> slot index and collect Delay steps.
        let mut step_to_rec_slot: HashMap<usize, usize> = HashMap::new();
        let mut rec_slot_to_step: HashMap<usize, usize> = HashMap::new();
        let mut delay_steps: Vec<usize> = Vec::new();
        for step in 0..n_steps {
            let s0 = self.grp.lane_nodes[0][step];
            match graph.node(s0) {
                SigNode::RecPrev { group, lane } => {
                    let (_, slot_idx, _) = layout.rec_soa[&(*group, *lane)];
                    step_to_rec_slot.insert(step, slot_idx);
                    rec_slot_to_step.insert(slot_idx, step);
                }
                SigNode::Delay { .. } => {
                    if !hoisted_delay_steps.contains(&step) {
                        return false;
                    }
                    delay_steps.push(step);
                }
                _ => {}
            }
        }
        if delay_steps.is_empty() {
            return false;
        }
        let delay_step_set: HashSet<usize> = delay_steps.iter().copied().collect();

        // All delay steps must read their input from the same `RecPrev` step (`s_ring`).
        let mut ring_rec_step_opt: Option<usize> = None;
        for &d_step in &delay_steps {
            let SoaOperand::Step(inp_step) = self.step_ops[d_step][0] else {
                return false;
            };
            if !step_to_rec_slot.contains_key(&inp_step) {
                return false;
            }
            match ring_rec_step_opt {
                None => ring_rec_step_opt = Some(inp_step),
                Some(prev) if prev == inp_step => {}
                Some(_) => return false,
            }
        }
        let Some(ring_rec_step) = ring_rec_step_opt else {
            return false;
        };
        let s_ring = step_to_rec_slot[&ring_rec_step];

        // Verify `ring_rec_step` is NOT used anywhere except as the input of `delay_steps`.
        if self
            .out_scratches
            .iter()
            .any(|&(st, _, _)| st == ring_rec_step)
        {
            return false;
        }
        if self
            .rec_next_ops
            .iter()
            .any(|op| matches!(*op, SoaOperand::Step(s) if s == ring_rec_step))
        {
            return false;
        }
        for (step, ops) in self.step_ops.iter().enumerate() {
            if delay_step_set.contains(&step) {
                continue;
            }
            if ops
                .iter()
                .any(|op| matches!(*op, SoaOperand::Step(s) if s == ring_rec_step))
            {
                return false;
            }
        }

        // Propagate `dep_non_ring[step]`: true if step transitively depends on any non-`s_ring` RecPrev.
        let mut dep_non_ring = vec![false; n_steps];
        for step in 0..n_steps {
            if delay_step_set.contains(&step) || step == ring_rec_step {
                dep_non_ring[step] = false;
                continue;
            }
            if let Some(&slot) = step_to_rec_slot.get(&step) {
                dep_non_ring[step] = slot != s_ring;
                continue;
            }
            let op_is_dep = |op: &SoaOperand, dep: &[bool]| -> bool {
                matches!(*op, SoaOperand::Step(s) if dep[s])
            };
            let is_dep = if let Some(fma) = self.fused_fmas.get(&step) {
                op_is_dep(&fma.a, &dep_non_ring)
                    || op_is_dep(&fma.b, &dep_non_ring)
                    || op_is_dep(&fma.c, &dep_non_ring)
            } else if matches!(
                graph.node(self.grp.lane_nodes[0][step]),
                SigNode::Select { .. }
            ) {
                let mut d = op_is_dep(&self.step_ops[step][1], &dep_non_ring)
                    || op_is_dep(&self.step_ops[step][2], &dep_non_ring);
                if let SoaOperand::Step(cs) = self.step_ops[step][0]
                    && self.fused_cmp_steps.contains(&cs)
                {
                    d |= op_is_dep(&self.step_ops[cs][0], &dep_non_ring)
                        || op_is_dep(&self.step_ops[cs][1], &dep_non_ring);
                } else {
                    d |= op_is_dep(&self.step_ops[step][0], &dep_non_ring);
                }
                d
            } else {
                self.step_ops[step]
                    .iter()
                    .any(|op| op_is_dep(op, &dep_non_ring))
            };
            dep_non_ring[step] = is_dep;
        }

        // Verify every non-`s_ring` RecPrev slot is `PureShift1` (`rec_next` is a Phase-1 step).
        let mut pure_shift_slots: Vec<(usize, usize)> = Vec::new(); // (slot, next_step)
        let mut step_to_shift_slot: HashMap<usize, usize> = HashMap::new();
        for slot in 0..n_rec {
            if slot == s_ring {
                continue;
            }
            let SoaOperand::Step(ns) = self.rec_next_ops[slot] else {
                return false;
            };
            if dep_non_ring[ns] || ns == ring_rec_step {
                return false;
            }
            pure_shift_slots.push((slot, ns));
            step_to_shift_slot.entry(ns).or_insert(slot);
        }

        let SoaOperand::Step(y_next_step) = self.rec_next_ops[s_ring] else {
            return false;
        };
        // Only place steps in Phase 1 if they are a `Delay` OR an ancestor of a `PureShift1`
        // `rec_next` (so downstream ops like `bright * tap` run in Phase 2 without an extra buffer!).
        let mut need_in_phase1 = vec![false; n_steps];
        for &d_step in &delay_steps {
            need_in_phase1[d_step] = true;
        }
        for &(_, ns) in &pure_shift_slots {
            need_in_phase1[ns] = true;
        }
        for step in (0..n_steps).rev() {
            if !need_in_phase1[step] {
                continue;
            }
            let mut mark_p1 = |op: &SoaOperand| {
                if let SoaOperand::Step(s) = *op
                    && s != ring_rec_step
                    && !dep_non_ring[s]
                {
                    need_in_phase1[s] = true;
                }
            };
            if let Some(fma) = self.fused_fmas.get(&step) {
                mark_p1(&fma.a);
                mark_p1(&fma.b);
                mark_p1(&fma.c);
            } else if matches!(
                graph.node(self.grp.lane_nodes[0][step]),
                SigNode::Select { .. }
            ) {
                mark_p1(&self.step_ops[step][1]);
                mark_p1(&self.step_ops[step][2]);
                if let SoaOperand::Step(cs) = self.step_ops[step][0]
                    && self.fused_cmp_steps.contains(&cs)
                {
                    mark_p1(&self.step_ops[cs][0]);
                    mark_p1(&self.step_ops[cs][1]);
                } else {
                    mark_p1(&self.step_ops[step][0]);
                }
            } else {
                for op in &self.step_ops[step] {
                    mark_p1(op);
                }
            }
        }

        let mut phase1_steps: Vec<usize> = Vec::new();
        let mut phase2_steps: Vec<usize> = Vec::new();
        for step in 0..n_steps {
            if step == ring_rec_step
                || self.fused_cmp_steps.contains(&step)
                || self.fused_fma_muls.contains(&step)
            {
                continue;
            }
            if step_to_rec_slot.contains_key(&step) {
                // Non-ring RecPrev slots are read directly from `sh_{slot}[t]` in Phase 2.
                continue;
            }
            if !dep_non_ring[step] && need_in_phase1[step] {
                phase1_steps.push(step);
            } else {
                phase2_steps.push(step);
            }
        }
        let phase1_set: HashSet<usize> = phase1_steps.iter().copied().collect();

        // Which Phase-1 steps are consumed by Phase 2 (and not already covered by `sh_{slot}[t+1]`)?
        let mut p1_buf_steps: HashSet<usize> = HashSet::new();
        let mut check_p2_op = |op: &SoaOperand| {
            if let SoaOperand::Step(s) = *op
                && phase1_set.contains(&s)
                && !step_to_shift_slot.contains_key(&s)
            {
                p1_buf_steps.insert(s);
            }
        };
        for &step in &phase2_steps {
            if let Some(fma) = self.fused_fmas.get(&step) {
                check_p2_op(&fma.a);
                check_p2_op(&fma.b);
                check_p2_op(&fma.c);
            } else if matches!(
                graph.node(self.grp.lane_nodes[0][step]),
                SigNode::Select { .. }
            ) {
                check_p2_op(&self.step_ops[step][1]);
                check_p2_op(&self.step_ops[step][2]);
                if let SoaOperand::Step(cs) = self.step_ops[step][0]
                    && self.fused_cmp_steps.contains(&cs)
                {
                    check_p2_op(&self.step_ops[cs][0]);
                    check_p2_op(&self.step_ops[cs][1]);
                } else {
                    check_p2_op(&self.step_ops[step][0]);
                }
            } else {
                for op in &self.step_ops[step] {
                    check_p2_op(op);
                }
            }
        }
        if phase1_set.contains(&y_next_step) && !step_to_shift_slot.contains_key(&y_next_step) {
            p1_buf_steps.insert(y_next_step);
        }
        let mut p1_buf_sorted: Vec<usize> = p1_buf_steps.iter().copied().collect();
        p1_buf_sorted.sort_unstable();

        // Map `(step, lane) -> out_sc_{pidx}`
        let mut out_sc_map: HashMap<(usize, usize), usize> = HashMap::new();
        for (pidx, &(step, l, _)) in self.out_scratches.iter().enumerate() {
            out_sc_map.insert((step, l), pidx);
        }

        // Emit runtime guard: every lane's min delay must satisfy `1 <= d_min < cap`.
        out.push_str("    let mut __dd_ok = n > 0;\n");
        let _ = writeln!(out, "    let mut __dd_min = [usize::MAX; {k}];");
        for l in 0..k {
            for &d_step in &delay_steps {
                let _ = writeln!(
                    out,
                    "    __dd_min[{l}] = __dd_min[{l}].min(d_off_{d_step}[{l}]);"
                );
            }
            let _ = writeln!(
                out,
                "    if __dd_min[{l}] == 0 || __dd_min[{l}] >= {cap} {{ __dd_ok = false; }}"
            );
        }
        out.push_str("    if __dd_ok {\n");
        for &(slot, _) in &pure_shift_slots {
            let _ = writeln!(out, "        let mut sh_{slot} = [0.0_f64; 65];");
        }
        for &p1s in &p1_buf_sorted {
            let _ = writeln!(out, "        let mut p1_{p1s} = [0.0_f64; 64];");
        }
        let fuse_p2_ring_write = !phase2_steps.is_empty() && !phase1_set.contains(&y_next_step);
        let any_needs_y_buf = !fuse_p2_ring_write
            && (0..k).any(|l| {
                !out_sc_map.contains_key(&(y_next_step, l)) && !phase1_set.contains(&y_next_step)
            });
        if any_needs_y_buf {
            out.push_str("        let mut y_buf = [0.0_f64; 64];\n");
        }

        for l in 0..k {
            out.push_str("        {\n");
            let _ = writeln!(
                out,
                "            let del_buf: &mut [f64] = &mut del_{owner_d}[{l}][..{cap}];"
            );
            let _ = writeln!(out, "            let mut w = iota_{owner_d};");
            let _ = writeln!(out, "            let mut r_ring = r_{s_ring}[{l}];");
            for &(slot, _) in &pure_shift_slots {
                let _ = writeln!(out, "            let mut r_sh_{slot} = r_{slot}[{l}];");
            }
            let y_out_pidx = out_sc_map.get(&(y_next_step, l)).copied();
            out.push_str("            let mut pos = 0usize;\n");
            out.push_str("            while pos < n {\n");
            out.push_str("                let rem = n - pos;\n");
            if fuse_p2_ring_write {
                let _ = writeln!(
                    out,
                    "                let w_avail = if w < {mask} {{ {mask} - w }} else {{ 1 }};"
                );
            } else {
                let _ = writeln!(out, "                let w_avail = {cap} - w;");
            }
            for &d_step in &delay_steps {
                let _ = writeln!(
                    out,
                    "                let rpos_{d_step} = w.wrapping_sub(d_off_{d_step}[{l}]) & {mask};"
                );
                let _ = writeln!(
                    out,
                    "                let ravail_{d_step} = {cap} - rpos_{d_step};"
                );
            }
            let mut m_expr = format!("rem.min(64).min(w_avail).min(__dd_min[{l}])");
            for &d_step in &delay_steps {
                let _ = write!(m_expr, ".min(ravail_{d_step})");
            }
            let _ = writeln!(out, "                let m = {m_expr};");
            for &(slot, _) in &pure_shift_slots {
                let _ = writeln!(out, "                sh_{slot}[0] = r_sh_{slot};");
            }

            // Phase 1: Pure delay-read & tap-interpolation loop (immutable `&del_buf` slices!).
            out.push_str("                {\n");
            for &d_step in &delay_steps {
                let _ = writeln!(
                    out,
                    "                    let dsl_{d_step}: &[f64] = &del_buf[rpos_{d_step}..rpos_{d_step} + m];"
                );
            }
            let scale_in = |expr: String, sl: usize| -> String {
                if let Some(scales) = in_scales
                    && let Some(c) = scales[sl]
                {
                    format!("({expr} * {})", f64_lit(c))
                } else {
                    expr
                }
            };
            let p1_op = |op: &SoaOperand| -> String {
                match *op {
                    SoaOperand::Step(s) => format!("v_{s}"),
                    SoaOperand::ConstScalar(v) => f64_lit(v),
                    SoaOperand::ConstVec(idx) => format!("KC_{idx}[{l}]"),
                    SoaOperand::ScalarInv(idx) => format!("ks_{idx}"),
                    SoaOperand::VecInv(idx) => format!("kv_{idx}[{l}]"),
                    SoaOperand::SampleScalar(idx) => {
                        let sl = self.sample_scalars[idx];
                        scale_in(format!("in_s_{sl}[pos + t]"), sl)
                    }
                    SoaOperand::SampleVec(idx) => {
                        let SoaSampleLane::Slice(sl) = self.sample_vecs[idx][l] else {
                            unreachable!();
                        };
                        scale_in(format!("in_s_{sl}[pos + t]"), sl)
                    }
                }
            };
            out.push_str("                    for t in 0..m {\n");
            for &step in &phase1_steps {
                if delay_step_set.contains(&step) {
                    let _ = writeln!(out, "                        let v_{step} = dsl_{step}[t];");
                } else {
                    let expr = self.emit_step_scalar_expr(graph, layout, step, &p1_op);
                    let _ = writeln!(out, "                        let v_{step} = {expr};");
                }
                for &(slot, ns) in &pure_shift_slots {
                    if ns == step {
                        let _ =
                            writeln!(out, "                        sh_{slot}[t + 1] = v_{step};");
                    }
                }
                if p1_buf_steps.contains(&step) {
                    let _ = writeln!(out, "                        p1_{step}[t] = v_{step};");
                }
                if let Some(&pidx) = out_sc_map.get(&(step, l)) {
                    let _ = writeln!(
                        out,
                        "                        out_sc_{pidx}[pos + t] = v_{step};"
                    );
                }
            }
            out.push_str("                    }\n");
            out.push_str("                }\n");

            // Phase 2: Post-tap stateless computation (8-wide AVX-512 across `t in 0..m`!).
            if !phase2_steps.is_empty() {
                out.push_str("                {\n");
                // Re-slice inputs and outputs to exact length `m` for zero-bounds-check AVX-512!
                let mut used_in_slices: Vec<usize> = Vec::new();
                for &sl in &self.sample_scalars {
                    if !used_in_slices.contains(&sl) {
                        used_in_slices.push(sl);
                    }
                }
                for lanes in &self.sample_vecs {
                    let SoaSampleLane::Slice(sl) = lanes[l] else {
                        unreachable!();
                    };
                    if !used_in_slices.contains(&sl) {
                        used_in_slices.push(sl);
                    }
                }
                for &sl in &used_in_slices {
                    let _ = writeln!(
                        out,
                        "                    let p2_in_{sl}: &[f64] = &in_s_{sl}[pos..pos + m];"
                    );
                }
                let mut p2_out_pidxs: Vec<usize> = Vec::new();
                for &step in &phase2_steps {
                    if let Some(&pidx) = out_sc_map.get(&(step, l))
                        && !p2_out_pidxs.contains(&pidx)
                    {
                        p2_out_pidxs.push(pidx);
                    }
                }
                for &pidx in &p2_out_pidxs {
                    let _ = writeln!(
                        out,
                        "                    let p2_out_{pidx}: &mut [f64] = &mut out_sc_{pidx}[pos..pos + m];"
                    );
                }
                let p2_op = |op: &SoaOperand| -> String {
                    match *op {
                        SoaOperand::Step(s) => {
                            if let Some(&slot) = step_to_rec_slot.get(&s) {
                                format!("sh_{slot}[t]")
                            } else if let Some(&slot) = step_to_shift_slot.get(&s) {
                                format!("sh_{slot}[t + 1]")
                            } else if p1_buf_steps.contains(&s) {
                                format!("p1_{s}[t]")
                            } else {
                                format!("v_{s}")
                            }
                        }
                        SoaOperand::ConstScalar(v) => f64_lit(v),
                        SoaOperand::ConstVec(idx) => format!("KC_{idx}[{l}]"),
                        SoaOperand::ScalarInv(idx) => format!("ks_{idx}"),
                        SoaOperand::VecInv(idx) => format!("kv_{idx}[{l}]"),
                        SoaOperand::SampleScalar(idx) => {
                            let sl = self.sample_scalars[idx];
                            scale_in(format!("p2_in_{sl}[t]"), sl)
                        }
                        SoaOperand::SampleVec(idx) => {
                            let SoaSampleLane::Slice(sl) = self.sample_vecs[idx][l] else {
                                unreachable!();
                            };
                            scale_in(format!("p2_in_{sl}[t]"), sl)
                        }
                    }
                };
                if fuse_p2_ring_write {
                    out.push_str("                    del_buf[w] = r_ring;\n");
                    let _ = writeln!(out, "                    if w < {mask} {{");
                    out.push_str(
                        "                        let dw_all: &mut [f64] = &mut del_buf[w + 1..w + 1 + m];\n",
                    );
                    out.push_str("                        for t in 0..m {\n");
                    for &step in &phase2_steps {
                        let expr = self.emit_step_scalar_expr(graph, layout, step, &p2_op);
                        let _ = writeln!(out, "                            let v_{step} = {expr};");
                        if let Some(&pidx) = out_sc_map.get(&(step, l)) {
                            let _ = writeln!(
                                out,
                                "                            p2_out_{pidx}[t] = v_{step};"
                            );
                        }
                        if step == y_next_step {
                            let _ = writeln!(out, "                            dw_all[t] = v_{step};");
                        }
                    }
                    out.push_str("                        }\n");
                    out.push_str("                        r_ring = dw_all[m - 1];\n");
                    out.push_str("                    } else {\n");
                    out.push_str("                        let t = 0usize;\n");
                    for &step in &phase2_steps {
                        let expr = self.emit_step_scalar_expr(graph, layout, step, &p2_op);
                        let _ = writeln!(out, "                        let v_{step} = {expr};");
                        if let Some(&pidx) = out_sc_map.get(&(step, l)) {
                            let _ = writeln!(
                                out,
                                "                        p2_out_{pidx}[0] = v_{step};"
                            );
                        }
                        if step == y_next_step {
                            let _ = writeln!(out, "                        r_ring = v_{step};");
                        }
                    }
                    out.push_str("                    }\n");
                    out.push_str("                }\n");
                } else {
                    out.push_str("                    for t in 0..m {\n");
                    for &step in &phase2_steps {
                        let expr = self.emit_step_scalar_expr(graph, layout, step, &p2_op);
                        let _ = writeln!(out, "                        let v_{step} = {expr};");
                        if let Some(&pidx) = out_sc_map.get(&(step, l)) {
                            let _ = writeln!(
                                out,
                                "                        p2_out_{pidx}[t] = v_{step};"
                            );
                        }
                        if step == y_next_step && y_out_pidx.is_none() {
                            let _ = writeln!(out, "                        y_buf[t] = v_{step};");
                        }
                    }
                    out.push_str("                    }\n");
                    out.push_str("                }\n");
                }
            }

            // Phase 3: Commit ring buffer writes & register state (skipped when fused into Phase 2).
            if !fuse_p2_ring_write {
                let y_slice = if let Some(pidx) = y_out_pidx {
                    format!("&out_sc_{pidx}[pos..pos + m]")
                } else if let Some(&slot) = step_to_shift_slot.get(&y_next_step) {
                    format!("&sh_{slot}[1..m + 1]")
                } else if p1_buf_steps.contains(&y_next_step) {
                    format!("&p1_{y_next_step}[..m]")
                } else {
                    "&y_buf[..m]".to_string()
                };
                let _ = writeln!(out, "                let y_src: &[f64] = {y_slice};");
                out.push_str("                del_buf[w] = r_ring;\n");
                out.push_str("                if m == 64 {\n");
                out.push_str("                    let wd: &mut [f64; 63] = std::convert::TryInto::try_into(&mut del_buf[w + 1..w + 64]).unwrap();\n");
                out.push_str("                    let ys: &[f64; 63] = std::convert::TryInto::try_into(&y_src[..63]).unwrap();\n");
                out.push_str("                    *wd = *ys;\n");
                out.push_str("                } else if m == 32 {\n");
                out.push_str("                    let wd: &mut [f64; 31] = std::convert::TryInto::try_into(&mut del_buf[w + 1..w + 32]).unwrap();\n");
                out.push_str("                    let ys: &[f64; 31] = std::convert::TryInto::try_into(&y_src[..31]).unwrap();\n");
                out.push_str("                    *wd = *ys;\n");
                out.push_str("                } else if m > 1 {\n");
                out.push_str(
                    "                    del_buf[w + 1..w + m].copy_from_slice(&y_src[..m - 1]);\n",
                );
                out.push_str("                }\n");
                out.push_str("                r_ring = y_src[m - 1];\n");
            }
            for &(slot, _) in &pure_shift_slots {
                let _ = writeln!(out, "                r_sh_{slot} = sh_{slot}[m];");
            }
            let _ = writeln!(out, "                w = (w + m) & {mask};");
            out.push_str("                pos += m;\n");
            out.push_str("            }\n");
            let _ = writeln!(out, "            r_{s_ring}[{l}] = r_ring;");
            for &(slot, _) in &pure_shift_slots {
                let _ = writeln!(out, "            r_{slot}[{l}] = r_sh_{slot};");
            }
            out.push_str("        }\n");
        }
        let _ = writeln!(
            out,
            "        iota_{owner_d} = (iota_{owner_d} + n) & {mask};"
        );
        for slot in 0..n_rec {
            let _ = writeln!(out, "        rec_states[{slot}] = r_{slot};");
        }
        let _ = writeln!(out, "        *del_{owner_d}_iota = iota_{owner_d};");
        out.push_str("        return;\n");
        out.push_str("    }\n");
        true
    }

    /// Emits the isolated `#[inline(never)] fn gedk_soa_stage_{g}` (and optional per-lane helper).
    fn emit_helper_fn(&self, ctx: &EmitRustContext<'_>, layout: &StateLayout, out: &mut String) {
        let fn_name = format!("gedk_soa_stage_{}", self.g_idx);
        self.emit_helper_fn_inner(ctx, layout, &fn_name, None, out);
    }

    fn emit_helper_fn_inner(
        &self,
        ctx: &EmitRustContext<'_>,
        layout: &StateLayout,
        fn_name: &str,
        in_scales: Option<&[Option<f64>]>,
        out: &mut String,
    ) {
        let graph = &ctx.compiled.graph;
        let g = self.g_idx;
        let k = self.k;
        let n_steps = self.grp.lane_nodes[0].len();
        let n_rec = self.grp.lane_rec_states.len();
        let impl_name = format!("{fn_name}_impl");

        let per_lane_outs = if self.lss_plan.is_some() || in_scales.is_some() {
            None
        } else {
            self.per_lane_libm_steps(graph, layout.fast_math)
        };
        if let Some(ref lane_out_steps) = per_lane_outs {
            self.emit_per_lane_libm_helper(graph, layout, lane_out_steps, out);
        }

        let mut params: Vec<String> = vec!["len: usize".to_string()];
        let mut arg_names: Vec<String> = vec!["len".to_string()];
        if !self.scalar_invs.is_empty() {
            params.push(format!("k_scalars: &[f64; {}]", self.scalar_invs.len()));
            arg_names.push("k_scalars".to_string());
        }
        if !self.vec_invs.is_empty() {
            params.push(format!("k_vecs: &[[f64; {k}]; {}]", self.vec_invs.len()));
            arg_names.push("k_vecs".to_string());
        }
        if let Some(lss) = &self.lss_plan
            && !lss.pool.exprs.is_empty()
        {
            params.push(format!("lss_c: &[[f64; {k}]; {}]", lss.pool.exprs.len()));
            arg_names.push("lss_c".to_string());
        }
        if n_rec > 0 {
            params.push(format!("rec_states: &mut [[f64; {k}]; {n_rec}]"));
            arg_names.push("rec_states".to_string());
        }
        for (d_idx, st) in self.delay_storages.iter().enumerate() {
            match *st {
                DelayStorage::Zero => {}
                DelayStorage::Scalar1 => {
                    params.push(format!("del_{d_idx}: &mut [f64; {k}]"));
                    arg_names.push(format!("del_{d_idx}"));
                }
                DelayStorage::Scalar2 => {
                    params.push(format!("del_{d_idx}_0: &mut [f64; {k}]"));
                    params.push(format!("del_{d_idx}_1: &mut [f64; {k}]"));
                    arg_names.push(format!("del_{d_idx}_0"));
                    arg_names.push(format!("del_{d_idx}_1"));
                }
                DelayStorage::ShiftArray(m) => {
                    params.push(format!("del_{d_idx}: &mut [[f64; {k}]; {m}]"));
                    arg_names.push(format!("del_{d_idx}"));
                }
                DelayStorage::RingBuffer { .. } => {
                    if let Some((owner_d, _, _)) = self.ring_owners[d_idx]
                        && owner_d == d_idx
                    {
                        params.push(format!("del_{d_idx}: &mut [Vec<f64>; {k}]"));
                        params.push(format!("del_{d_idx}_iota: &mut usize"));
                        arg_names.push(format!("del_{d_idx}"));
                        arg_names.push(format!("del_{d_idx}_iota"));
                    }
                }
            }
        }
        for &tbl in &self.tables {
            params.push(format!("tbl_{tbl}: &[f64]"));
            arg_names.push(format!("tbl_{tbl}"));
        }
        for i in 0..self.in_slices.len() {
            params.push(format!("in_s_{i}: &[f64]"));
            arg_names.push(format!("in_s_{i}"));
        }
        for idx in 0..self.out_scratches.len() {
            params.push(format!("out_sc_{idx}: &mut [f64]"));
            arg_names.push(format!("out_sc_{idx}"));
        }

        if layout.fast_math {
            out.push_str("#[inline(always)]\n#[allow(clippy::too_many_arguments)]\n");
            let _ = writeln!(
                out,
                "fn {impl_name}<const HW_FMA: bool>({}) {{",
                params.join(", ")
            );
        } else {
            out.push_str("#[inline(never)]\n#[allow(clippy::too_many_arguments)]\n");
            let _ = writeln!(out, "fn {fn_name}({}) {{", params.join(", "));
        }

        if let Some(lss) = &self.lss_plan {
            // Normalized Linear State-Space SIMD kernel (`FastMath`):
            // `s[t] = M s[t-1] + B x[t] + bias_r`, `y[t] = C s[t] + D x[t] + bias_y`
            out.push_str("    let mut n = len;\n");
            for i in 0..self.in_slices.len() {
                let _ = writeln!(out, "    n = n.min(in_s_{i}.len());");
            }
            for idx in 0..self.out_scratches.len() {
                let _ = writeln!(out, "    n = n.min(out_sc_{idx}.len());");
            }
            for i in 0..self.in_slices.len() {
                let _ = writeln!(out, "    let in_s_{i} = &in_s_{i}[..n];");
            }
            for idx in 0..self.out_scratches.len() {
                let _ = writeln!(out, "    let out_sc_{idx} = &mut out_sc_{idx}[..n];");
            }
            for idx in 0..self.scalar_invs.len() {
                let _ = writeln!(out, "    let ks_{idx} = k_scalars[{idx}];");
            }
            for idx in 0..lss.pool.exprs.len() {
                let _ = writeln!(out, "    let lc_{idx} = lss_c[{idx}];");
            }
            for slot in 0..n_rec {
                let _ = writeln!(out, "    let mut r_{slot} = rec_states[{slot}];");
            }
            out.push_str("    for i in 0..n {\n");
            for (idx, &sl) in self.sample_scalars.iter().enumerate() {
                let _ = writeln!(out, "        let xs_{idx} = in_s_{sl}[i];");
            }
            for (idx, lanes) in self.sample_vecs.iter().enumerate() {
                let elems: Vec<String> = lanes
                    .iter()
                    .map(|sl| match *sl {
                        SoaSampleLane::Slice(s) => format!("in_s_{s}[i]"),
                        SoaSampleLane::Const(v) => f64_lit(v),
                        SoaSampleLane::ScalarInv(si) => format!("ks_{si}"),
                    })
                    .collect();
                let _ = writeln!(
                    out,
                    "        let xv_{idx}: [f64; {k}] = [{}];",
                    elems.join(", ")
                );
            }
            let x_expr_owned = lss
                .x_op
                .as_ref()
                .map(|op| self.operand_lane_expr(op, "v", "l"));
            let x_expr = x_expr_owned.as_deref();

            if let Some(out_form) = &lss.fused_output {
                for slot in 0..n_rec {
                    let _ = writeln!(out, "        let mut nr_{slot} = [0.0_f64; {k}];");
                }
                let _ = writeln!(out, "        let mut yv = [0.0_f64; {k}];");
                let _ = writeln!(out, "        for l in 0..{k} {{");
                for row in 0..n_rec {
                    let bias_opt = lss_coeff_lane_expr(lss.bias_r[row], "l");
                    let bx_opt = if let Some(xe) = x_expr
                        && !matches!(lss.vec_b[row], LssCoeffRef::Zero)
                    {
                        let bxe =
                            emit_lss_affine_rs(&[(lss.vec_b[row], xe.to_string())], bias_opt, "l");
                        let _ = writeln!(out, "            let bx_{row} = {bxe};");
                        Some(format!("bx_{row}"))
                    } else {
                        bias_opt
                    };
                    let terms: Vec<(LssCoeffRef, String)> = (0..n_rec)
                        .map(|col| (lss.mat_m[row][col], format!("r_{col}[l]")))
                        .collect();
                    let nr_expr = emit_lss_affine_rs(&terms, bx_opt, "l");
                    let _ = writeln!(out, "            nr_{row}[l] = {nr_expr};");
                }
                let y_expr = emit_lss_output_expr(out_form, n_rec, x_expr, "l");
                let _ = writeln!(out, "            yv[l] = {y_expr};");
                out.push_str("        }\n");
                for slot in 0..n_rec {
                    let _ = writeln!(out, "        r_{slot} = nr_{slot};");
                }
                for (pidx, &(_, l, _)) in self.out_scratches.iter().enumerate() {
                    let _ = writeln!(out, "        out_sc_{pidx}[i] = yv[{l}];");
                }
            } else {
                let mut rec_next_step_slot: HashMap<usize, usize> = HashMap::new();
                for (slot, op) in self.rec_next_ops.iter().enumerate() {
                    if let SoaOperand::Step(s) = *op {
                        rec_next_step_slot.entry(s).or_insert(slot);
                    }
                }
                let mut rec_prev_step_slot: HashMap<usize, usize> = HashMap::new();
                for (step, &sid) in self.grp.lane_nodes[0].iter().enumerate().take(n_steps) {
                    if let SigNode::RecPrev { group, lane } = graph.node(sid) {
                        let (_, slot_idx, _) = layout.rec_soa[&(*group, *lane)];
                        rec_prev_step_slot.insert(step, slot_idx);
                    }
                }
                let mut extra_out_slots: HashMap<usize, usize> = HashMap::new();
                let mut extra_out_steps: Vec<usize> = Vec::new();
                for &(step, _, _) in &self.out_scratches {
                    if !rec_prev_step_slot.contains_key(&step)
                        && !rec_next_step_slot.contains_key(&step)
                        && !extra_out_slots.contains_key(&step)
                    {
                        let idx = extra_out_steps.len();
                        extra_out_slots.insert(step, idx);
                        extra_out_steps.push(step);
                    }
                }
                for (pidx, &(step, l, _)) in self.out_scratches.iter().enumerate() {
                    if let Some(&slot) = rec_prev_step_slot.get(&step) {
                        let _ = writeln!(out, "        out_sc_{pidx}[i] = r_{slot}[{l}];");
                    }
                }
                for slot in 0..n_rec {
                    let _ = writeln!(out, "        let mut nr_{slot} = [0.0_f64; {k}];");
                }
                for idx in 0..extra_out_steps.len() {
                    let _ = writeln!(out, "        let mut ov_{idx} = [0.0_f64; {k}];");
                }
                let _ = writeln!(out, "        for l in 0..{k} {{");
                for row in 0..n_rec {
                    let bias_opt = lss_coeff_lane_expr(lss.bias_r[row], "l");
                    let bx_opt = if let Some(xe) = x_expr
                        && !matches!(lss.vec_b[row], LssCoeffRef::Zero)
                    {
                        let bxe =
                            emit_lss_affine_rs(&[(lss.vec_b[row], xe.to_string())], bias_opt, "l");
                        let _ = writeln!(out, "            let bx_{row} = {bxe};");
                        Some(format!("bx_{row}"))
                    } else {
                        bias_opt
                    };
                    let terms: Vec<(LssCoeffRef, String)> = (0..n_rec)
                        .map(|col| (lss.mat_m[row][col], format!("r_{col}[l]")))
                        .collect();
                    let nr_expr = emit_lss_affine_rs(&terms, bx_opt, "l");
                    let _ = writeln!(out, "            nr_{row}[l] = {nr_expr};");
                }
                for (oidx, &step) in extra_out_steps.iter().enumerate() {
                    let out_form = &lss.step_outputs[&step];
                    let oexpr = emit_lss_output_expr(out_form, n_rec, x_expr, "l");
                    let _ = writeln!(out, "            ov_{oidx}[l] = {oexpr};");
                }
                out.push_str("        }\n");
                for slot in 0..n_rec {
                    let _ = writeln!(out, "        r_{slot} = nr_{slot};");
                }
                for (pidx, &(step, l, _)) in self.out_scratches.iter().enumerate() {
                    if rec_prev_step_slot.contains_key(&step) {
                        continue;
                    }
                    if let Some(&slot) = rec_next_step_slot.get(&step) {
                        let _ = writeln!(out, "        out_sc_{pidx}[i] = nr_{slot}[{l}];");
                    } else {
                        let oidx = extra_out_slots[&step];
                        let _ = writeln!(out, "        out_sc_{pidx}[i] = ov_{oidx}[{l}];");
                    }
                }
            }
            out.push_str("    }\n");
            for slot in 0..n_rec {
                let _ = writeln!(out, "    rec_states[{slot}] = r_{slot};");
            }
            out.push_str("}\n\n");
            if layout.fast_math {
                emit_x86_fma_dispatch_fn(
                    &format!("gedk_soa_stage_{g}"),
                    &format!("gedk_soa_stage_{g}_impl"),
                    &params,
                    &arg_names,
                    out,
                );
            }
            return;
        }

        if let Some(ref lane_out_steps) = per_lane_outs {
            for (idx, vals) in self.const_vecs.iter().enumerate() {
                let elems: Vec<String> = vals.iter().map(|&v| f64_lit(v)).collect();
                let _ = writeln!(
                    out,
                    "    const KC_{idx}: [f64; {k}] = [{}];",
                    elems.join(", ")
                );
            }
            // Map `(step, lane) -> out_sc_{idx}` parameter index.
            let mut out_param_map: HashMap<(usize, usize), usize> = HashMap::new();
            for (idx, &(step, l, _)) in self.out_scratches.iter().enumerate() {
                out_param_map.insert((step, l), idx);
            }
            if n_rec > 0 {
                let binds: Vec<String> = (0..n_rec).map(|s| format!("rec_s_{s}")).collect();
                let _ = writeln!(out, "    let [{}] = rec_states;", binds.join(", "));
            }
            let lane_turbo = if layout.fast_math { "::<HW_FMA>" } else { "" };
            for l in 0..k {
                let mut call_args: Vec<String> = vec!["len".to_string()];
                if !self.scalar_invs.is_empty() {
                    call_args.push("k_scalars".to_string());
                }
                for idx in 0..self.const_vecs.len() {
                    call_args.push(format!("KC_{idx}[{l}]"));
                }
                for idx in 0..self.vec_invs.len() {
                    call_args.push(format!("k_vecs[{idx}][{l}]"));
                }
                for s in 0..n_rec {
                    call_args.push(format!("&mut rec_s_{s}[{l}]"));
                }
                for &tbl in &self.tables {
                    call_args.push(format!("tbl_{tbl}"));
                }
                for &sl in &self.sample_scalars {
                    call_args.push(format!("in_s_{sl}"));
                }
                for lanes in &self.sample_vecs {
                    let SoaSampleLane::Slice(sl) = lanes[l] else {
                        unreachable!();
                    };
                    call_args.push(format!("in_s_{sl}"));
                }
                for &ostep in lane_out_steps {
                    let pidx = out_param_map[&(ostep, l)];
                    call_args.push(format!("out_sc_{pidx}"));
                }
                let _ = writeln!(
                    out,
                    "    gedk_soa_lane_{g}{lane_turbo}({});",
                    call_args.join(", ")
                );
            }
            out.push_str("}\n\n");
            if layout.fast_math {
                emit_x86_fma_dispatch_fn(
                    &format!("gedk_soa_stage_{g}"),
                    &format!("gedk_soa_stage_{g}_impl"),
                    &params,
                    &arg_names,
                    out,
                );
            }
            return;
        }

        // Static constant lane vectors live in `.rodata`.
        for (idx, vals) in self.const_vecs.iter().enumerate() {
            let elems: Vec<String> = vals.iter().map(|&v| f64_lit(v)).collect();
            let _ = writeln!(
                out,
                "    const KC_{idx}: [f64; {k}] = [{}];",
                elems.join(", ")
            );
        }

        // Eliminate all slice bounds checks inside the hot loop via `n = len.min(...)` + re-slicing.
        out.push_str("    let mut n = len;\n");
        for i in 0..self.in_slices.len() {
            let _ = writeln!(out, "    n = n.min(in_s_{i}.len());");
        }
        for idx in 0..self.out_scratches.len() {
            let _ = writeln!(out, "    n = n.min(out_sc_{idx}.len());");
        }
        for i in 0..self.in_slices.len() {
            let _ = writeln!(out, "    let in_s_{i} = &in_s_{i}[..n];");
        }
        for idx in 0..self.out_scratches.len() {
            let _ = writeln!(out, "    let out_sc_{idx} = &mut out_sc_{idx}[..n];");
        }
        for (d_idx, st) in self.delay_storages.iter().enumerate() {
            if let DelayStorage::RingBuffer { .. } = *st
                && let Some((owner_d, max_cap, _)) = self.ring_owners[d_idx]
                && owner_d == d_idx
            {
                let _ = writeln!(
                    out,
                    "    for __dl in del_{d_idx}.iter() {{ if __dl.len() < {max_cap} {{ return; }} }}"
                );
            }
        }

        // Bind invariant scalars & vectors into local SSA registers.
        for idx in 0..self.scalar_invs.len() {
            let _ = writeln!(out, "    let ks_{idx} = k_scalars[{idx}];");
        }
        for idx in 0..self.vec_invs.len() {
            let _ = writeln!(out, "    let kv_{idx} = k_vecs[{idx}];");
        }
        for slot in 0..n_rec {
            let _ = writeln!(out, "    let mut r_{slot} = rec_states[{slot}];");
        }
        for (d_idx, st) in self.delay_storages.iter().enumerate() {
            match *st {
                DelayStorage::Scalar1 => {
                    let _ = writeln!(out, "    let mut d_{d_idx} = *del_{d_idx};");
                }
                DelayStorage::Scalar2 => {
                    let _ = writeln!(out, "    let mut d_{d_idx}_0 = *del_{d_idx}_0;");
                    let _ = writeln!(out, "    let mut d_{d_idx}_1 = *del_{d_idx}_1;");
                }
                DelayStorage::RingBuffer { .. } => {
                    if let Some((owner_d, _, eff_mask)) = self.ring_owners[d_idx]
                        && owner_d == d_idx
                    {
                        let _ = writeln!(
                            out,
                            "    let mut iota_{d_idx} = *del_{d_idx}_iota & {eff_mask};"
                        );
                    }
                }
                DelayStorage::Zero | DelayStorage::ShiftArray(_) => {}
            }
        }

        // Precompute loop-invariant delay offsets `[usize; K]` once before `for i in 0..n`.
        let mut hoisted_delay_steps: HashSet<usize> = HashSet::new();
        if !self.grp.lane_delays.is_empty() {
            for step in 0..n_steps {
                let s0 = self.grp.lane_nodes[0][step];
                if matches!(graph.node(s0), SigNode::Delay { .. }) {
                    let dp = &layout.delay_plans[&s0];
                    if dp.storage != DelayStorage::Zero
                        && matches!(
                            self.step_ops[step][1],
                            SoaOperand::ConstScalar(_)
                                | SoaOperand::ConstVec(_)
                                | SoaOperand::ScalarInv(_)
                                | SoaOperand::VecInv(_)
                        )
                    {
                        let del_l = self.operand_arr_lane_expr(&self.step_ops[step][1], "l");
                        let idx_expr = if dp.elide_saturation {
                            format!("({del_l} as usize)")
                        } else {
                            format!("gedk_sat_idx({del_l}, {})", dp.max_delay)
                        };
                        let _ = writeln!(
                            out,
                            "    let mut d_off_{step} = [0usize; {k}]; for l in 0..{k} {{ d_off_{step}[l] = {idx_expr}; }}"
                        );
                        hoisted_delay_steps.insert(step);
                    }
                }
            }
        }

        let _ = self.try_emit_delay_decoupled_time_vec(
            graph,
            layout,
            &hoisted_delay_steps,
            in_scales,
            out,
        );

        let scale_in_scalar = |expr: String, sl: usize| -> String {
            if let Some(scales) = in_scales
                && let Some(c) = scales[sl]
            {
                format!("({expr} * {})", f64_lit(c))
            } else {
                expr
            }
        };
        out.push_str("    for i in 0..n {\n");
        for (idx, &sl) in self.sample_scalars.iter().enumerate() {
            let rhs = scale_in_scalar(format!("in_s_{sl}[i]"), sl);
            let _ = writeln!(out, "        let xs_{idx} = {rhs};");
        }
        for (idx, lanes) in self.sample_vecs.iter().enumerate() {
            let elems: Vec<String> = lanes
                .iter()
                .map(|sl| match *sl {
                    SoaSampleLane::Slice(s) => scale_in_scalar(format!("in_s_{s}[i]"), s),
                    SoaSampleLane::Const(v) => f64_lit(v),
                    SoaSampleLane::ScalarInv(si) => format!("ks_{si}"),
                })
                .collect();
            let _ = writeln!(
                out,
                "        let xv_{idx}: [f64; {k}] = [{}];",
                elems.join(", ")
            );
        }

        if self.grp.lane_delays.is_empty() {
            // Delay-free pure SIMD lane-fused loop: ZERO intermediate `[f64; K]` temporaries!
            // LLVM unrolls `for l in 0..K` and SLP-vectorizes directly into 256-bit AVX2 `ymm`.
            let mut rec_next_step_slot: HashMap<usize, usize> = HashMap::new();
            for (slot, op) in self.rec_next_ops.iter().enumerate() {
                if let SoaOperand::Step(s) = *op {
                    rec_next_step_slot.entry(s).or_insert(slot);
                }
            }
            let mut rec_prev_step_slot: HashMap<usize, usize> = HashMap::new();
            for (step, &sid) in self.grp.lane_nodes[0].iter().enumerate().take(n_steps) {
                if let SigNode::RecPrev { group, lane } = graph.node(sid) {
                    let (_, slot_idx, _) = layout.rec_soa[&(*group, *lane)];
                    rec_prev_step_slot.insert(step, slot_idx);
                }
            }
            // Escaping steps that are neither RecPrev nor rec_next need a compact `[f64; K]` output slot.
            let mut extra_out_slots: HashMap<usize, usize> = HashMap::new();
            let mut extra_out_steps: Vec<usize> = Vec::new();
            for &(step, _, _) in &self.out_scratches {
                if !rec_prev_step_slot.contains_key(&step)
                    && !rec_next_step_slot.contains_key(&step)
                    && !extra_out_slots.contains_key(&step)
                {
                    let idx = extra_out_steps.len();
                    extra_out_slots.insert(step, idx);
                    extra_out_steps.push(step);
                }
            }

            // Write pre-update RecPrev scratch outputs before updating `r_*`.
            for (pidx, &(step, l, _)) in self.out_scratches.iter().enumerate() {
                if let Some(&slot) = rec_prev_step_slot.get(&step) {
                    let _ = writeln!(out, "        out_sc_{pidx}[i] = r_{slot}[{l}];");
                }
            }

            for slot in 0..n_rec {
                let _ = writeln!(out, "        let mut nr_{slot} = [0.0_f64; {k}];");
            }
            for idx in 0..extra_out_steps.len() {
                let _ = writeln!(out, "        let mut ov_{idx} = [0.0_f64; {k}];");
            }

            let _ = writeln!(out, "        for l in 0..{k} {{");
            for step in 0..n_steps {
                if self.fused_cmp_steps.contains(&step) || self.fused_fma_muls.contains(&step) {
                    continue;
                }
                let s0 = self.grp.lane_nodes[0][step];
                if let Some(&slot) = rec_prev_step_slot.get(&step) {
                    let _ = writeln!(out, "            let v_{step} = r_{slot}[l];");
                    continue;
                }
                let op_fn = |op: &SoaOperand| self.operand_lane_expr(op, "v", "l");
                let expr = match graph.node(s0) {
                    SigNode::Delay { .. } => op_fn(&self.step_ops[step][0]),
                    _ => self.emit_step_scalar_expr(graph, layout, step, &op_fn),
                };
                let _ = writeln!(out, "            let v_{step} = {expr};");
                if let Some(&oidx) = extra_out_slots.get(&step) {
                    let _ = writeln!(out, "            ov_{oidx}[l] = v_{step};");
                }
            }
            for (slot, op) in self.rec_next_ops.iter().enumerate() {
                let expr = self.operand_lane_expr(op, "v", "l");
                let _ = writeln!(out, "            nr_{slot}[l] = {expr};");
            }
            out.push_str("        }\n");

            for slot in 0..n_rec {
                let _ = writeln!(out, "        r_{slot} = nr_{slot};");
            }
            for (pidx, &(step, l, _)) in self.out_scratches.iter().enumerate() {
                if rec_prev_step_slot.contains_key(&step) {
                    continue;
                }
                if let Some(&slot) = rec_next_step_slot.get(&step) {
                    let _ = writeln!(out, "        out_sc_{pidx}[i] = nr_{slot}[{l}];");
                } else {
                    let oidx = extra_out_slots[&step];
                    let _ = writeln!(out, "        out_sc_{pidx}[i] = ov_{oidx}[{l}];");
                }
            }
        } else {
            // Delay-containing SoA stage inside isolated helper (hoisted state + zero bounds checks).
            let mut out_by_step: HashMap<usize, Vec<(usize, usize)>> = HashMap::new();
            for (pidx, &(step, l, _)) in self.out_scratches.iter().enumerate() {
                out_by_step.entry(step).or_default().push((l, pidx));
            }
            let mut delay_slot_counter = 0usize;
            let mut written_ring_owners: HashSet<usize> = HashSet::new();
            let mut active_ring_owners: Vec<(usize, usize)> = Vec::new();
            for step in 0..n_steps {
                if self.fused_cmp_steps.contains(&step) || self.fused_fma_muls.contains(&step) {
                    continue;
                }
                let s0 = self.grp.lane_nodes[0][step];
                match graph.node(s0) {
                    SigNode::RecPrev { group, lane } => {
                        let (_, slot_idx, _) = layout.rec_soa[&(*group, *lane)];
                        let _ = writeln!(out, "        let sv_{step}: [f64; {k}] = r_{slot_idx};");
                    }
                    SigNode::Delay { .. } => {
                        let inp_l = self.operand_arr_lane_expr(&self.step_ops[step][0], "l");
                        let del_l = self.operand_arr_lane_expr(&self.step_ops[step][1], "l");
                        let dp = &layout.delay_plans[&s0];
                        if dp.storage == DelayStorage::Zero {
                            let _ = writeln!(
                                out,
                                "        let mut sv_{step} = [0.0_f64; {k}]; for l in 0..{k} {{ sv_{step}[l] = {inp_l}; }}"
                            );
                        } else {
                            let d_idx = delay_slot_counter;
                            delay_slot_counter += 1;
                            let idx_expr = if hoisted_delay_steps.contains(&step) {
                                format!("d_off_{step}[l]")
                            } else if dp.elide_saturation {
                                format!("(f64::trunc({del_l}) as usize)")
                            } else {
                                format!("gedk_sat_idx({del_l}, {})", dp.max_delay)
                            };
                            match dp.storage {
                                DelayStorage::Zero => unreachable!(),
                                DelayStorage::Scalar1 => {
                                    let _ = writeln!(
                                        out,
                                        "        let mut sv_{step} = [0.0_f64; {k}];"
                                    );
                                    let _ = writeln!(
                                        out,
                                        "        for l in 0..{k} {{ let __in = {inp_l}; let __d = {idx_expr}; sv_{step}[l] = if __d == 0 {{ __in }} else {{ d_{d_idx}[l] }}; d_{d_idx}[l] = __in; }}"
                                    );
                                }
                                DelayStorage::Scalar2 => {
                                    let _ = writeln!(
                                        out,
                                        "        let mut sv_{step} = [0.0_f64; {k}];"
                                    );
                                    let _ = writeln!(
                                        out,
                                        "        for l in 0..{k} {{ let __in = {inp_l}; let __d = {idx_expr}; sv_{step}[l] = match __d {{ 0 => __in, 1 => d_{d_idx}_0[l], _ => d_{d_idx}_1[l] }}; d_{d_idx}_1[l] = d_{d_idx}_0[l]; d_{d_idx}_0[l] = __in; }}"
                                    );
                                }
                                DelayStorage::ShiftArray(m) => {
                                    let _ = writeln!(
                                        out,
                                        "        let mut __din = [0.0_f64; {k}]; for l in 0..{k} {{ __din[l] = {inp_l}; }}"
                                    );
                                    let _ = writeln!(
                                        out,
                                        "        let mut sv_{step} = [0.0_f64; {k}];"
                                    );
                                    let _ = writeln!(
                                        out,
                                        "        for l in 0..{k} {{ let __d = {idx_expr}; sv_{step}[l] = if __d == 0 {{ __din[l] }} else {{ del_{d_idx}[__d - 1][l] }}; }}"
                                    );
                                    let _ = writeln!(
                                        out,
                                        "        for __k in (1..{m}).rev() {{ del_{d_idx}[__k] = del_{d_idx}[__k - 1]; }}"
                                    );
                                    let _ = writeln!(out, "        del_{d_idx}[0] = __din;");
                                }
                                DelayStorage::RingBuffer { mask, .. } => {
                                    let (owner_d, _, eff_mask) =
                                        self.ring_owners[d_idx].unwrap_or((d_idx, mask + 1, mask));
                                    if written_ring_owners.insert(owner_d) {
                                        let _ = writeln!(
                                            out,
                                            "        let mut __din = [0.0_f64; {k}]; for l in 0..{k} {{ __din[l] = {inp_l}; }}"
                                        );
                                        let _ = writeln!(
                                            out,
                                            "        for l in 0..{k} {{ del_{owner_d}[l][iota_{owner_d}] = __din[l]; }}"
                                        );
                                        active_ring_owners.push((owner_d, eff_mask));
                                    }
                                    let _ = writeln!(
                                        out,
                                        "        let mut sv_{step} = [0.0_f64; {k}];"
                                    );
                                    let _ = writeln!(
                                        out,
                                        "        for l in 0..{k} {{ let __d = {idx_expr}; sv_{step}[l] = del_{owner_d}[l][iota_{owner_d}.wrapping_sub(__d) & {eff_mask}]; }}"
                                    );
                                }
                            }
                        }
                    }
                    _ => {
                        let op_fn = |op: &SoaOperand| self.operand_arr_lane_expr(op, "l");
                        let expr = self.emit_step_scalar_expr(graph, layout, step, &op_fn);
                        let _ = writeln!(
                            out,
                            "        let mut sv_{step} = [0.0_f64; {k}]; for l in 0..{k} {{ sv_{step}[l] = {expr}; }}"
                        );
                    }
                }
                if let Some(outs) = out_by_step.get(&step) {
                    for &(l, pidx) in outs {
                        let _ = writeln!(out, "        out_sc_{pidx}[i] = sv_{step}[{l}];");
                    }
                }
            }
            for &(owner_d, eff_mask) in &active_ring_owners {
                let _ = writeln!(
                    out,
                    "        iota_{owner_d} = (iota_{owner_d} + 1) & {eff_mask};"
                );
            }
            for (slot, op) in self.rec_next_ops.iter().enumerate() {
                match *op {
                    SoaOperand::Step(s) => {
                        let _ = writeln!(out, "        let __nr_{slot} = sv_{s};");
                    }
                    _ => {
                        let expr = self.operand_arr_lane_expr(op, "l");
                        let _ = writeln!(
                            out,
                            "        let mut __nr_{slot} = [0.0_f64; {k}]; for l in 0..{k} {{ __nr_{slot}[l] = {expr}; }}"
                        );
                    }
                }
            }
            for slot in 0..n_rec {
                let _ = writeln!(out, "        r_{slot} = __nr_{slot};");
            }
        }

        out.push_str("    }\n");
        for slot in 0..n_rec {
            let _ = writeln!(out, "    rec_states[{slot}] = r_{slot};");
        }
        for (d_idx, st) in self.delay_storages.iter().enumerate() {
            match *st {
                DelayStorage::Scalar1 => {
                    let _ = writeln!(out, "    *del_{d_idx} = d_{d_idx};");
                }
                DelayStorage::Scalar2 => {
                    let _ = writeln!(out, "    *del_{d_idx}_0 = d_{d_idx}_0;");
                    let _ = writeln!(out, "    *del_{d_idx}_1 = d_{d_idx}_1;");
                }
                DelayStorage::RingBuffer { .. } => {
                    if let Some((owner_d, _, _)) = self.ring_owners[d_idx]
                        && owner_d == d_idx
                    {
                        let _ = writeln!(out, "    *del_{d_idx}_iota = iota_{d_idx};");
                    }
                }
                DelayStorage::Zero | DelayStorage::ShiftArray(_) => {}
            }
        }
        out.push_str("}\n\n");
        if layout.fast_math {
            emit_x86_fma_dispatch_fn(fn_name, &impl_name, &params, &arg_names, out);
        }
    }

    fn emit_per_lane_libm_helper(
        &self,
        graph: &SignalGraph,
        layout: &StateLayout,
        lane_out_steps: &[usize],
        out: &mut String,
    ) {
        let g = self.g_idx;
        let n_steps = self.grp.lane_nodes[0].len();
        let n_rec = self.grp.lane_rec_states.len();

        let mut params: Vec<String> = vec!["len: usize".to_string()];
        if !self.scalar_invs.is_empty() {
            params.push(format!("k_scalars: &[f64; {}]", self.scalar_invs.len()));
        }
        for idx in 0..self.const_vecs.len() {
            params.push(format!("kc_{idx}: f64"));
        }
        for idx in 0..self.vec_invs.len() {
            params.push(format!("kv_{idx}: f64"));
        }
        for s in 0..n_rec {
            params.push(format!("r_{s}_ref: &mut f64"));
        }
        for &tbl in &self.tables {
            params.push(format!("tbl_{tbl}: &[f64]"));
        }
        for idx in 0..self.sample_scalars.len() {
            params.push(format!("xs_in_{idx}: &[f64]"));
        }
        for idx in 0..self.sample_vecs.len() {
            params.push(format!("xv_in_{idx}: &[f64]"));
        }
        for idx in 0..lane_out_steps.len() {
            params.push(format!("out_{idx}: &mut [f64]"));
        }

        if layout.fast_math {
            out.push_str("#[inline(always)]\n#[allow(clippy::too_many_arguments)]\n");
            let _ = writeln!(
                out,
                "fn gedk_soa_lane_{g}<const HW_FMA: bool>({}) {{",
                params.join(", ")
            );
        } else {
            out.push_str("#[inline(never)]\n#[allow(clippy::too_many_arguments)]\n");
            let _ = writeln!(out, "fn gedk_soa_lane_{g}({}) {{", params.join(", "));
        }
        out.push_str("    let mut n = len;\n");
        for idx in 0..self.sample_scalars.len() {
            let _ = writeln!(out, "    n = n.min(xs_in_{idx}.len());");
        }
        for idx in 0..self.sample_vecs.len() {
            let _ = writeln!(out, "    n = n.min(xv_in_{idx}.len());");
        }
        for idx in 0..lane_out_steps.len() {
            let _ = writeln!(out, "    n = n.min(out_{idx}.len());");
        }
        for idx in 0..self.sample_scalars.len() {
            let _ = writeln!(out, "    let xs_in_{idx} = &xs_in_{idx}[..n];");
        }
        for idx in 0..self.sample_vecs.len() {
            let _ = writeln!(out, "    let xv_in_{idx} = &xv_in_{idx}[..n];");
        }
        for idx in 0..lane_out_steps.len() {
            let _ = writeln!(out, "    let out_{idx} = &mut out_{idx}[..n];");
        }
        for idx in 0..self.scalar_invs.len() {
            let _ = writeln!(out, "    let ks_{idx} = k_scalars[{idx}];");
        }
        for s in 0..n_rec {
            let _ = writeln!(out, "    let mut r_{s} = *r_{s}_ref;");
        }

        let mut step_to_out_idx: HashMap<usize, usize> = HashMap::new();
        for (oidx, &step) in lane_out_steps.iter().enumerate() {
            step_to_out_idx.insert(step, oidx);
        }

        let lane_op = |op: &SoaOperand| -> String {
            match *op {
                SoaOperand::Step(s) => format!("v_{s}"),
                SoaOperand::ConstScalar(v) => f64_lit(v),
                SoaOperand::ConstVec(idx) => format!("kc_{idx}"),
                SoaOperand::ScalarInv(idx) => format!("ks_{idx}"),
                SoaOperand::VecInv(idx) => format!("kv_{idx}"),
                SoaOperand::SampleScalar(idx) => format!("xs_{idx}"),
                SoaOperand::SampleVec(idx) => format!("xv_{idx}"),
            }
        };

        out.push_str("    for i in 0..n {\n");
        for idx in 0..self.sample_scalars.len() {
            let _ = writeln!(out, "        let xs_{idx} = xs_in_{idx}[i];");
        }
        for idx in 0..self.sample_vecs.len() {
            let _ = writeln!(out, "        let xv_{idx} = xv_in_{idx}[i];");
        }
        for step in 0..n_steps {
            if self.fused_cmp_steps.contains(&step) || self.fused_fma_muls.contains(&step) {
                continue;
            }
            let s0 = self.grp.lane_nodes[0][step];
            let expr = match graph.node(s0) {
                SigNode::RecPrev { group, lane } => {
                    let (_, slot_idx, _) = layout.rec_soa[&(*group, *lane)];
                    format!("r_{slot_idx}")
                }
                SigNode::Delay { .. } => lane_op(&self.step_ops[step][0]),
                _ => self.emit_step_scalar_expr(graph, layout, step, &lane_op),
            };
            let _ = writeln!(out, "        let v_{step} = {expr};");
            if let Some(&oidx) = step_to_out_idx.get(&step) {
                let _ = writeln!(out, "        out_{oidx}[i] = v_{step};");
            }
        }
        for (s, op) in self.rec_next_ops.iter().enumerate() {
            let _ = writeln!(out, "        let nr_{s} = {};", lane_op(op));
        }
        for s in 0..n_rec {
            let _ = writeln!(out, "        r_{s} = nr_{s};");
        }
        out.push_str("    }\n");
        for s in 0..n_rec {
            let _ = writeln!(out, "    *r_{s}_ref = r_{s};");
        }
        out.push_str("}\n\n");
    }
}

fn emit_panel_and_misc(ctx: &EmitRustContext<'_>, out: &mut String) {
    if let Some(midi) = &ctx.program.functional_midi {
        super::midi_codegen::emit_rust_use_midi_methods(
            midi,
            !ctx.compiled.midi_usage.is_empty(),
            out,
        );
    } else {
        if !ctx.compiled.midi_usage.is_empty() {
            out.push_str(
                "    pub fn push_midi_short(&mut self, offset: u32, status: u8, data1: u8, data2: u8) {\n\
                 \x20       if !self.fn_midi_q_fresh {\n\
                 \x20           self.clear_fn_midi_queue();\n\
                 \x20           self.fn_midi_q_fresh = true;\n\
                 \x20       }\n\
                 \x20       self.admit_fn_midi_event(offset, status, data1, data2);\n\
                 \x20   }\n\n\
                 \x20   pub fn push_midi_sysex(&mut self, _offset: u32, _bytes: &[u8]) {\n\
                 \x20       // Unrelated SysEx messages do not consume functional MIDI queue slots.\n\
                 \x20   }\n\n\
                 \x20   pub fn advance_midi_to(&mut self, sample_offset: usize) {\n\
                 \x20       while (self.fn_midi_sample_pos as usize) < sample_offset {\n\
                 \x20           self.advance_midi_sample();\n\
                 \x20       }\n\
                 \x20   }\n\n\
                 \x20   pub fn sync_midi_only(&mut self, samplesblock: usize) {\n\
                 \x20       self.sync_fn_midi_only(samplesblock);\n\
                 \x20   }\n\n",
            );
        } else {
            out.push_str(
                "    pub fn push_midi_short(&mut self, offset: u32, status: u8, data1: u8, data2: u8) {\n\
                 \x20       if !self.midi_in_fresh {\n\
                 \x20           self.midi_in.clear();\n\
                 \x20           self.midi_in_pos = 0;\n\
                 \x20           self.midi_in_fresh = true;\n\
                 \x20       }\n\
                 \x20       let len = gedk_midi_short_len(status);\n\
                 \x20       self.midi_in.push(offset, &[status, data1, data2][..len]);\n\
                 \x20   }\n\n\
                 \x20   pub fn push_midi_sysex(&mut self, offset: u32, bytes: &[u8]) {\n\
                 \x20       if !self.midi_in_fresh {\n\
                 \x20           self.midi_in.clear();\n\
                 \x20           self.midi_in_pos = 0;\n\
                 \x20           self.midi_in_fresh = true;\n\
                 \x20       }\n\
                 \x20       self.midi_in.push(offset, bytes);\n\
                 \x20   }\n\n\
                 \x20   pub fn advance_midi_to(&mut self, _sample_offset: usize) {}\n\n\
                 \x20   pub fn sync_midi_only(&mut self, _samplesblock: usize) {}\n\n",
            );
        }
        out.push_str(
            "    pub fn drain_midi_out<F: FnMut(u32, &[u8])>(&mut self, mut f: F) {\n\
             \x20       for idx in 0..self.midi_out.len() {\n\
             \x20           f(self.midi_out.offset(idx), self.midi_out.bytes(idx));\n\
             \x20       }\n\
             \x20       self.midi_out.clear();\n\
             \x20   }\n\n\
             \x20   pub fn take_midi_dropped(&mut self) -> u32 {\n\
             \x20       let received = std::mem::take(&mut self.midi_in.dropped);\n\
             \x20       let sent = std::mem::take(&mut self.midi_out.dropped);\n\
             \x20       received.saturating_add(sent)\n\
             \x20   }\n\n",
        );
        super::midi_codegen::emit_rust_default_native_midi_bridge(out);
    }
    out.push_str(
        "    pub fn load_resource_bytes(&mut self, _handle_or_name: &str, _data: &[u8]) {}\n\n\
         \x20   pub fn load_audio_resource(\n\
         \x20       &mut self,\n\
         \x20       _handle_or_name: &str,\n\
         \x20       _channels: usize,\n\
         \x20       _sample_rate: f64,\n\
         \x20       _interleaved: &[f64],\n\
         \x20   ) {}\n\n\
         \x20   pub fn read_meter(&self, index: usize) -> f64 {\n\
         \x20       self.meters.get(index).copied().unwrap_or(0.0_f64)\n\
         \x20   }\n\n\
         \x20   pub fn write_meter(&mut self, index: usize, value: f64) {\n\
         \x20       if let Some(slot) = self.meters.get_mut(index) {\n\
         \x20           *slot = value;\n\
         \x20       }\n\
         \x20   }\n\n",
    );

    out.push_str("    pub fn display_buffer(&self, index: usize) -> &[f64] {\n");
    out.push_str("        match index {\n");
    for d in &ctx.panel.displays {
        let _ = writeln!(out, "            {} => &self.disp_{},", d.index, d.index);
    }
    out.push_str("            _ => &[],\n");
    out.push_str("        }\n");
    out.push_str("    }\n\n");

    out.push_str(
        "    pub fn pdc_delay(&self) -> f64 { self.pdc_delay }\n\n\
         \x20   pub fn ext_tail_size(&self) -> f64 { self.ext_tail_size }\n\n\
         \x20   pub fn gain_reduction_db(&self) -> f64 { self.ext_gr_meter }\n\n\
         \x20   pub fn serialize_save(&mut self) -> Vec<f64> { Vec::new() }\n\n\
         \x20   pub fn serialize_load(&mut self, _state: &[f64]) {}\n",
    );
}

fn emit_unary_rs(op: UnaryOp, a: &str) -> String {
    match op {
        UnaryOp::Neg => format!("(-({a}))"),
        UnaryOp::Not => format!("(if gedk_truthy({a}) {{ 0.0_f64 }} else {{ 1.0_f64 }})"),
        UnaryOp::BitNot => format!("gedk_bit_not({a})"),
    }
}

fn emit_binary_rs(op: BinaryOp, a: &str, b: &str) -> String {
    match op {
        BinaryOp::Add => format!("({a} + {b})"),
        BinaryOp::Sub => format!("({a} - {b})"),
        BinaryOp::Mul => format!("({a} * {b})"),
        BinaryOp::Div => format!("gedk_div({a}, {b})"),
        BinaryOp::Mod => format!("gedk_rem({a}, {b})"),
        BinaryOp::Pow => format!("f64::powf({a}, {b})"),
        BinaryOp::Eq => format!("(if {a} == {b} {{ 1.0_f64 }} else {{ 0.0_f64 }})"),
        BinaryOp::Ne => format!("(if {a} != {b} {{ 1.0_f64 }} else {{ 0.0_f64 }})"),
        BinaryOp::Lt => format!("(if {a} < {b} {{ 1.0_f64 }} else {{ 0.0_f64 }})"),
        BinaryOp::Le => format!("(if {a} <= {b} {{ 1.0_f64 }} else {{ 0.0_f64 }})"),
        BinaryOp::Gt => format!("(if {a} > {b} {{ 1.0_f64 }} else {{ 0.0_f64 }})"),
        BinaryOp::Ge => format!("(if {a} >= {b} {{ 1.0_f64 }} else {{ 0.0_f64 }})"),
        BinaryOp::BitAnd => format!("gedk_bit_and({a}, {b})"),
        BinaryOp::BitOr => format!("gedk_bit_or({a}, {b})"),
        BinaryOp::BitXor => format!("gedk_bit_xor({a}, {b})"),
        BinaryOp::Shl => format!("gedk_bit_shl({a}, {b})"),
        BinaryOp::Shr => format!("gedk_bit_shr({a}, {b})"),
    }
}

fn emit_math1_rs(f: MathFn1, a: &str, use_faithful_trig: bool) -> String {
    emit_math1_rs_checked(f, a, use_faithful_trig, false, false)
}

fn emit_math1_rs_checked(
    f: MathFn1,
    a: &str,
    use_faithful_math: bool,
    proven_positive: bool,
    proven_nonneg: bool,
) -> String {
    match f {
        MathFn1::Sin => {
            if use_faithful_math {
                format!("gedk_sin_faithful_f64::<HW_FMA>({a})")
            } else {
                format!("f64::sin({a})")
            }
        }
        MathFn1::Cos => {
            if use_faithful_math {
                format!("gedk_cos_faithful_f64::<HW_FMA>({a})")
            } else {
                format!("f64::cos({a})")
            }
        }
        MathFn1::Tan => {
            if use_faithful_math {
                format!("gedk_tan_faithful_f64::<HW_FMA>({a})")
            } else {
                format!("f64::tan({a})")
            }
        }
        MathFn1::Asin => format!("f64::asin({a})"),
        MathFn1::Acos => format!("f64::acos({a})"),
        MathFn1::Atan => format!("f64::atan({a})"),
        MathFn1::Sqrt => {
            if proven_nonneg {
                format!("f64::sqrt({a})")
            } else {
                format!("gedk_sqrt({a})")
            }
        }
        MathFn1::Exp => {
            if use_faithful_math {
                format!("gedk_exp_faithful_f64::<HW_FMA>({a})")
            } else {
                format!("f64::exp({a})")
            }
        }
        MathFn1::Log => match (use_faithful_math, proven_positive) {
            (true, true) => format!("gedk_ln_faithful_pos_f64::<HW_FMA>({a})"),
            (true, false) => format!("gedk_ln_faithful_f64::<HW_FMA>({a})"),
            (false, true) => format!("f64::ln({a})"),
            (false, false) => format!("gedk_ln({a})"),
        },
        MathFn1::Log10 => match (use_faithful_math, proven_positive) {
            (true, true) => format!("gedk_log10_faithful_pos_f64::<HW_FMA>({a})"),
            (true, false) => format!("gedk_log10_faithful_f64::<HW_FMA>({a})"),
            (false, true) => format!("f64::log10({a})"),
            (false, false) => format!("gedk_log10({a})"),
        },
        MathFn1::Log2 => match (use_faithful_math, proven_positive) {
            (true, true) => format!("gedk_log2_faithful_pos_f64::<HW_FMA>({a})"),
            (true, false) => format!("gedk_log2_faithful_f64::<HW_FMA>({a})"),
            (false, true) => format!("f64::log2({a})"),
            (false, false) => format!("gedk_log2({a})"),
        },
        MathFn1::Abs => format!("f64::abs({a})"),
        MathFn1::Sign => format!("gedk_sign({a})"),
        MathFn1::Floor => format!("f64::floor({a})"),
        MathFn1::Ceil => format!("f64::ceil({a})"),
        MathFn1::Round => format!("f64::round({a})"),
        MathFn1::Trunc => format!("f64::trunc({a})"),
        MathFn1::InvSqrt => {
            if proven_positive {
                format!("(1.0_f64 / f64::sqrt({a}))")
            } else {
                format!("gedk_invsqrt({a})")
            }
        }
        MathFn1::Sqr => format!("({a} * {a})"),
    }
}

fn emit_math2_rs(f: MathFn2, a: &str, b: &str) -> String {
    match f {
        MathFn2::Atan2 => format!("f64::atan2({a}, {b})"),
        MathFn2::Pow => format!("f64::powf({a}, {b})"),
        MathFn2::Min => format!("f64::min({a}, {b})"),
        MathFn2::Max => format!("f64::max({a}, {b})"),
    }
}
