//! Pure-Rust branchless, vectorizable faithful `f64` transcendental math helpers
//! (`exp`, `ln`, `log10`, `log2`, `tan`) and selective codegen prelude emitter.
//!
//! All core functions are parameterized by `const HW_FMA: bool`:
//! - `HW_FMA = true`: uses `f64::mul_add` so runtime-dispatched
//!   `#[target_feature(enable = "avx512f,avx512vl,fma")]` or `avx2,fma` callers
//!   emit hardware `vfmadd` instructions even in portable `x86-64` builds.
//! - `HW_FMA = false`: uses plain `a * b + c` so scalar fallbacks emit zero
//!   `libm::fma()` PLT calls.

/// Flags selecting which faithful `f64` helper functions to emit into a generated
/// Rust DSP prelude.
#[derive(Debug, Clone, Copy, Default)]
pub struct FaithfulMathFlags {
    pub fma: bool,
    pub exp: bool,
    pub ln: bool,
    pub ln_pos: bool,
    pub log10: bool,
    pub log10_pos: bool,
    pub log2: bool,
    pub log2_pos: bool,
    pub tan: bool,
}

const FAITHFUL_FMA_SRC: &str = r#"/// Generic portable FMA helper: emits hardware `vfmadd` when `HW_FMA = true` inside
/// FMA-enabled target-feature regions, and plain `a * b + c` (no `libm::fma` PLT call)
/// when `HW_FMA = false`.
#[inline(always)]
pub fn gedk_fma<const HW_FMA: bool>(a: f64, b: f64, c: f64) -> f64 {
    if HW_FMA { a.mul_add(b, c) } else { a * b + c }
}
"#;

const FAITHFUL_TWO_PROD_ERR_SRC: &str = r#"/// Exact branchless rounding residual `a * b - p` where `p = a * b`.
#[inline(always)]
fn gedk_two_prod_err<const HW_FMA: bool>(a: f64, b: f64, p: f64) -> f64 {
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
"#;

const FAITHFUL_EXP_F64_SRC: &str = r#"/// Branchless, call-free faithful `exp(x)` in `f64` (`<= 2 ULP` across `[-700, 700]`).
/// Handles underflow (`x <= -745.2` -> `0.0`), subnormals down to `-745.0`, overflow
/// (`x >= 709.7827...` -> `+inf`), and exact `exp(0.0) == 1.0`.
#[inline(always)]
pub fn gedk_exp_faithful_f64<const HW_FMA: bool>(x: f64) -> f64 {
    const INV_LN2: f64 = 1.442_695_040_888_963_4_f64;
    const LN2_HI: f64 = 0.693_147_180_369_123_8_f64; // 0x3FE6_2E42_FEE0_0000 (21 trailing zeros)
    const LN2_LO: f64 = 1.908_214_929_270_587_7e-10_f64;
    const SHIFTER: f64 = 6_755_399_441_055_744.0_f64; // 1.5 * 2^52
    const SHIFTER_BITS: i64 = 0x4338_0000_0000_0000_i64;

    let xc = x.clamp(-750.0_f64, 710.0_f64);
    let z = gedk_fma::<HW_FMA>(xc, INV_LN2, SHIFTER);
    let k_f = z - SHIFTER;
    let k = (z.to_bits() as i64).wrapping_sub(SHIFTER_BITS);

    let r_hi = gedk_fma::<HW_FMA>(-k_f, LN2_HI, xc);
    let r = gedk_fma::<HW_FMA>(-k_f, LN2_LO, r_hi);

    // Degree-13 Taylor polynomial on |r| <= ln(2)/2 (truncation error < 4e-18).
    let r2 = r * r;
    let mut p_even = 2.087_675_698_786_81e-9_f64; // 1/12!
    let mut p_odd = 1.605_904_383_682_161_3e-10_f64; // 1/13!
    p_even = gedk_fma::<HW_FMA>(r2, p_even, 2.755_731_922_398_589e-7_f64); // 1/10!
    p_odd = gedk_fma::<HW_FMA>(r2, p_odd, 2.505_210_838_544_172e-8_f64); // 1/11!
    p_even = gedk_fma::<HW_FMA>(r2, p_even, 2.480_158_730_158_73e-5_f64); // 1/8!
    p_odd = gedk_fma::<HW_FMA>(r2, p_odd, 2.755_731_922_398_589_3e-6_f64); // 1/9!
    p_even = gedk_fma::<HW_FMA>(r2, p_even, 0.001_388_888_888_888_889_f64); // 1/6!
    p_odd = gedk_fma::<HW_FMA>(r2, p_odd, 0.000_198_412_698_412_698_4_f64); // 1/7!
    p_even = gedk_fma::<HW_FMA>(r2, p_even, 0.041_666_666_666_666_664_f64); // 1/4!
    p_odd = gedk_fma::<HW_FMA>(r2, p_odd, 0.008_333_333_333_333_333_f64); // 1/5!
    p_even = gedk_fma::<HW_FMA>(r2, p_even, 0.5_f64); // 1/2!
    p_odd = gedk_fma::<HW_FMA>(r2, p_odd, 0.166_666_666_666_666_66_f64); // 1/3!
    let poly_tail = gedk_fma::<HW_FMA>(r, p_odd, p_even);
    let p = 1.0_f64 + gedk_fma::<HW_FMA>(r2, poly_tail, r);

    // Split exponent so both scale factors remain normal f64s across [-750, 710].
    let k1 = k >> 1;
    let k2 = k - k1;
    let s1 = f64::from_bits(((k1 + 1023) as u64) << 52);
    let s2 = f64::from_bits(((k2 + 1023) as u64) << 52);
    (p * s1) * s2
}
"#;

const FAITHFUL_LN_CORE_F64_SRC: &str = r#"/// Branchless IEEE-754 range reduction and compensated odd-series mantissa `ln` core
/// for `x > 0` finite normal. Returns `(e_f64, ln_m_hi, ln_m_lo)` such that
/// `ln(x) = e_f64 * ln(2) + ln_m_hi + ln_m_lo` with `m in [sqrt(0.5), sqrt(2))`.
#[inline(always)]
fn gedk_ln_mantissa_f64<const HW_FMA: bool>(x: f64) -> (f64, f64, f64) {
    let bits = x.to_bits();
    let e = ((bits.wrapping_sub(0x3FE6_A09E_667F_3BCD_u64)) as i64) >> 52;
    let m = f64::from_bits(bits.wrapping_sub((e as u64) << 52));

    // Exact compensated u = (m - 1) / (m + 1) so ln_m stays full precision.
    let d = m - 1.0_f64;
    let s = m + 1.0_f64;
    let v = s - m;
    let s_lo = (m - (s - v)) + (1.0_f64 - v);
    let u = d / s;
    let us = u * s;
    let us_err = gedk_two_prod_err::<HW_FMA>(u, s, us);
    let u_lo = (((d - us) - us_err) - u * s_lo) / s;

    let u2 = u * u;
    let u4 = u2 * u2;

    // 2-stream Estrin evaluation of 1/3 + u^2/5 + ... + u^18/21 on u^2 <= 0.02944.
    let mut even = 0.052_631_578_947_368_42_f64; // 1/19
    let mut odd = 0.047_619_047_619_047_616_f64; // 1/21
    even = gedk_fma::<HW_FMA>(u4, even, 0.066_666_666_666_666_67_f64); // 1/15
    odd = gedk_fma::<HW_FMA>(u4, odd, 0.058_823_529_411_764_705_f64); // 1/17
    even = gedk_fma::<HW_FMA>(u4, even, 0.090_909_090_909_090_91_f64); // 1/11
    odd = gedk_fma::<HW_FMA>(u4, odd, 0.076_923_076_923_076_93_f64); // 1/13
    even = gedk_fma::<HW_FMA>(u4, even, 0.142_857_142_857_142_85_f64); // 1/7
    odd = gedk_fma::<HW_FMA>(u4, odd, 0.111_111_111_111_111_1_f64); // 1/9
    even = gedk_fma::<HW_FMA>(u4, even, 0.333_333_333_333_333_3_f64); // 1/3
    odd = gedk_fma::<HW_FMA>(u4, odd, 0.2_f64); // 1/5
    let poly = gedk_fma::<HW_FMA>(u2, odd, even);

    let two_u = u + u;
    let two_u_lo = u_lo + u_lo;
    let tail = gedk_fma::<HW_FMA>(two_u * u2, poly, two_u_lo);
    let ln_m_hi = two_u + tail;
    let ln_m_lo = tail - (ln_m_hi - two_u);
    (e as f64, ln_m_hi, ln_m_lo)
}
"#;

const FAITHFUL_LN_POS_F64_SRC: &str = r#"/// Branchless, call-free faithful `ln(x)` for positive finite normal `x` (`<= 2 ULP`
/// across `[1e-300, 1e300]`, exact `ln(1.0) == 0.0`).
#[inline(always)]
pub fn gedk_ln_faithful_pos_f64<const HW_FMA: bool>(x: f64) -> f64 {
    const LN2_HI: f64 = 0.693_147_180_369_123_8_f64; // 0x3FE6_2E42_FEE0_0000 (21 trailing zeros)
    const LN2_LO: f64 = 1.908_214_929_270_587_7e-10_f64;
    let (e_f, ln_m_hi, ln_m_lo) = gedk_ln_mantissa_f64::<HW_FMA>(x);
    let lo = gedk_fma::<HW_FMA>(e_f, LN2_LO, ln_m_hi + ln_m_lo);
    let hi = e_f * LN2_HI;
    let s = hi + lo;
    let v = s - hi;
    let rem = (hi - (s - v)) + (lo - v);
    s + rem
}
"#;

const FAITHFUL_LN_F64_SRC: &str = r#"/// Faithful `ln(x)` matching gedk semantics (`x <= 0.0` returns `0.0`).
#[inline(always)]
pub fn gedk_ln_faithful_f64<const HW_FMA: bool>(x: f64) -> f64 {
    if x > 0.0_f64 {
        gedk_ln_faithful_pos_f64::<HW_FMA>(x)
    } else {
        0.0_f64
    }
}
"#;

const FAITHFUL_LOG10_POS_F64_SRC: &str = r#"/// Branchless, call-free faithful `log10(x)` for positive finite normal `x` (`<= 2 ULP`
/// across `[1e-300, 1e300]`, exact `log10(1.0) == 0.0`).
#[inline(always)]
pub fn gedk_log10_faithful_pos_f64<const HW_FMA: bool>(x: f64) -> f64 {
    const LN2_HI: f64 = 0.693_147_180_369_123_8_f64;
    const LN2_LO: f64 = 1.908_214_929_270_587_7e-10_f64;
    const LOG10_E_HI: f64 = 0.434_294_481_903_251_8_f64;
    const LOG10_E_LO: f64 = 1.098_319_650_216_765e-17_f64;
    let (e_f, ln_m_hi, ln_m_lo) = gedk_ln_mantissa_f64::<HW_FMA>(x);

    // Split ln(x) into hi + lo via Knuth TwoSum before exact hi/lo scaling by log10(e).
    let ln_hi_raw = e_f * LN2_HI;
    let ln_lo_raw = gedk_fma::<HW_FMA>(e_f, LN2_LO, ln_m_hi);
    let ln_hi = ln_hi_raw + ln_lo_raw;
    let v = ln_hi - ln_hi_raw;
    let ln_lo = (ln_hi_raw - (ln_hi - v)) + (ln_lo_raw - v) + ln_m_lo;

    let p_hi = ln_hi * LOG10_E_HI;
    let p_err = gedk_two_prod_err::<HW_FMA>(ln_hi, LOG10_E_HI, p_hi);
    let p_lo = gedk_fma::<HW_FMA>(
        ln_hi,
        LOG10_E_LO,
        gedk_fma::<HW_FMA>(ln_lo, LOG10_E_HI, p_err),
    );
    p_hi + p_lo
}
"#;

const FAITHFUL_LOG10_F64_SRC: &str = r#"/// Faithful `log10(x)` matching gedk semantics (`x <= 0.0` returns `0.0`).
#[inline(always)]
pub fn gedk_log10_faithful_f64<const HW_FMA: bool>(x: f64) -> f64 {
    if x > 0.0_f64 {
        gedk_log10_faithful_pos_f64::<HW_FMA>(x)
    } else {
        0.0_f64
    }
}
"#;

const FAITHFUL_LOG2_POS_F64_SRC: &str = r#"/// Branchless, call-free faithful `log2(x)` for positive finite normal `x` (`<= 2 ULP`
/// across `[1e-300, 1e300]`, exact for powers of two).
#[inline(always)]
pub fn gedk_log2_faithful_pos_f64<const HW_FMA: bool>(x: f64) -> f64 {
    const LOG2_E_HI: f64 = 1.442_695_040_888_963_4_f64;
    const LOG2_E_LO: f64 = 2.035_527_374_093_103_3e-17_f64;
    let (e_f, ln_m_hi, ln_m_lo) = gedk_ln_mantissa_f64::<HW_FMA>(x);

    let p_hi = ln_m_hi * LOG2_E_HI;
    let p_err = gedk_two_prod_err::<HW_FMA>(ln_m_hi, LOG2_E_HI, p_hi);
    let p_lo = gedk_fma::<HW_FMA>(
        ln_m_hi,
        LOG2_E_LO,
        gedk_fma::<HW_FMA>(ln_m_lo, LOG2_E_HI, p_err),
    );
    let s = e_f + p_hi;
    let v = s - e_f;
    let s_lo = (e_f - (s - v)) + (p_hi - v);
    s + (s_lo + p_lo)
}
"#;

const FAITHFUL_LOG2_F64_SRC: &str = r#"/// Faithful `log2(x)` matching gedk semantics (`x <= 0.0` returns `0.0`).
#[inline(always)]
pub fn gedk_log2_faithful_f64<const HW_FMA: bool>(x: f64) -> f64 {
    if x > 0.0_f64 {
        gedk_log2_faithful_pos_f64::<HW_FMA>(x)
    } else {
        0.0_f64
    }
}
"#;

const FAITHFUL_TAN_F64_SRC: &str = r#"/// Branchless, call-free faithful `tan(x)` in `f64` (`<= 2 ULP` across `[-1e6, 1e6]`
/// away from exact poles, `<= 1 ULP` across `[0.0, 1.4]`).
/// Uses 3-part Cody-Waite reduction by `pi/2`, compensated `sin/cos` Taylor cores on
/// `|r| <= pi/4`, a branchless quadrant swap, and a single compensated reciprocal.
#[inline(always)]
pub fn gedk_tan_faithful_f64<const HW_FMA: bool>(x: f64) -> f64 {
    const INV_PI2: f64 = 0.636_619_772_367_581_4_f64;
    const PI2_HI: f64 = 1.570_796_326_734_125_6_f64; // 0x3FF9_21FB_5440_0000 (22 trailing zeros)
    const PI2_MID: f64 = 6.077_100_506_303_966e-11_f64; // 0x3DD0_B461_1A60_0000 (21 trailing zeros)
    const PI2_LO: f64 = 2.022_266_248_795_950_6e-21_f64; // 0x3BA3_198A_2E03_7073
    const SHIFTER: f64 = 6_755_399_441_055_744.0_f64; // 1.5 * 2^52

    let shifted = gedk_fma::<HW_FMA>(x, INV_PI2, SHIFTER);
    let q_bits = shifted.to_bits();
    let q = shifted - SHIFTER;

    // 3-part Cody-Waite reduction with exact Knuth TwoSum residual capture for r_lo.
    let t0 = gedk_fma::<HW_FMA>(-q, PI2_HI, x);
    let b_mid = -q * PI2_MID;
    let t1 = t0 + b_mid;
    let v1 = t1 - t0;
    let e1 = (t0 - (t1 - v1)) + (b_mid - v1);
    let b_lo = -q * PI2_LO;
    let r = t1 + b_lo;
    let v2 = r - t1;
    let e2 = (t1 - (r - v2)) + (b_lo - v2);
    let r_lo = e1 + e2;

    // Compensated sin and cos Taylor cores on |r| <= pi/4 (truncation error < 2e-18).
    let sq = r * r;
    let sq2 = sq * sq;

    let mut s_e = gedk_fma::<HW_FMA>(
        sq2,
        -7.647_163_731_819_816e-13_f64,
        -2.505_210_838_544_172e-8_f64,
    ); // -1/15!, -1/11!
    s_e = gedk_fma::<HW_FMA>(sq2, s_e, -0.000_198_412_698_412_698_4_f64); // -1/7!
    s_e = gedk_fma::<HW_FMA>(sq2, s_e, -0.166_666_666_666_666_66_f64); // -1/3!
    let mut s_o = gedk_fma::<HW_FMA>(
        sq2,
        1.605_904_383_682_161_3e-10_f64,
        2.755_731_922_398_589_3e-6_f64,
    ); // 1/13!, 1/9!
    s_o = gedk_fma::<HW_FMA>(sq2, s_o, 0.008_333_333_333_333_333_f64); // 1/5!
    let s_tail = gedk_fma::<HW_FMA>(sq, s_o, s_e);

    let mut c_e = gedk_fma::<HW_FMA>(
        sq2,
        4.779_477_332_387_385e-14_f64,
        2.087_675_698_786_81e-9_f64,
    ); // 1/16!, 1/12!
    c_e = gedk_fma::<HW_FMA>(sq2, c_e, 2.480_158_730_158_73e-5_f64); // 1/8!
    c_e = gedk_fma::<HW_FMA>(sq2, c_e, 0.041_666_666_666_666_664_f64); // 1/4!
    let mut c_o = gedk_fma::<HW_FMA>(
        sq2,
        -1.147_074_559_772_972_5e-11_f64,
        -2.755_731_922_398_589e-7_f64,
    ); // -1/14!, -1/10!
    c_o = gedk_fma::<HW_FMA>(sq2, c_o, -0.001_388_888_888_888_889_f64); // -1/6!
    let c_tail = gedk_fma::<HW_FMA>(sq, c_o, c_e);

    let h_cos = gedk_fma::<HW_FMA>(-0.5_f64, sq, 1.0_f64);
    let l_cos = gedk_fma::<HW_FMA>(-0.5_f64, sq, 1.0_f64 - h_cos);
    let c_t = gedk_fma::<HW_FMA>(sq2, c_tail, l_cos);
    let c0 = h_cos + c_t;
    let s_t = (r * sq) * s_tail;
    let s0 = r + s_t;

    let s_lo = gedk_fma::<HW_FMA>(r_lo, c0, s_t - (s0 - r));
    let c_lo = gedk_fma::<HW_FMA>(-r_lo, s0, c_t - (c0 - h_cos));

    // Branchless quadrant swap: even -> (s0, s_lo)/(c0, c_lo), odd -> (-c0, -c_lo)/(s0, s_lo).
    let odd_mask = (0_u64).wrapping_sub(q_bits & 1);
    let n_hi = f64::from_bits((s0.to_bits() & !odd_mask) | ((-c0).to_bits() & odd_mask));
    let n_lo = f64::from_bits((s_lo.to_bits() & !odd_mask) | ((-c_lo).to_bits() & odd_mask));
    let d_hi = f64::from_bits((c0.to_bits() & !odd_mask) | (s0.to_bits() & odd_mask));
    let d_lo = f64::from_bits((c_lo.to_bits() & !odd_mask) | (s_lo.to_bits() & odd_mask));

    // Single reciprocal with compensated residual (<= 1 ULP for both HW_FMA=true/false).
    let recip = 1.0_f64 / d_hi;
    let q0 = n_hi * recip;
    let p_qd = q0 * d_hi;
    let prod_err = gedk_two_prod_err::<HW_FMA>(q0, d_hi, p_qd);
    let rem = ((n_hi - p_qd) - prod_err) + gedk_fma::<HW_FMA>(-q0, d_lo, n_lo);
    gedk_fma::<HW_FMA>(rem, recip, q0)
}
"#;

/// Emits only the requested faithful `f64` helper functions (and their direct
/// internal dependencies) into `out`, matching the definitions in this module verbatim.
pub fn emit_faithful_math_prelude(flags: FaithfulMathFlags, out: &mut String) {
    let need_log_core =
        flags.ln || flags.ln_pos || flags.log10 || flags.log10_pos || flags.log2 || flags.log2_pos;
    let need_ln_pos = flags.ln || flags.ln_pos;
    let need_log10_pos = flags.log10 || flags.log10_pos;
    let need_log2_pos = flags.log2 || flags.log2_pos;
    let need_two_prod = need_log_core || flags.tan;
    let need_fma = flags.fma || flags.exp || need_two_prod;

    if need_fma {
        out.push_str(FAITHFUL_FMA_SRC);
        out.push('\n');
    }
    if need_two_prod {
        out.push_str(FAITHFUL_TWO_PROD_ERR_SRC);
        out.push('\n');
    }
    if flags.exp {
        out.push_str(FAITHFUL_EXP_F64_SRC);
        out.push('\n');
    }
    if need_log_core {
        out.push_str(FAITHFUL_LN_CORE_F64_SRC);
        out.push('\n');
    }
    if need_ln_pos {
        out.push_str(FAITHFUL_LN_POS_F64_SRC);
        out.push('\n');
    }
    if flags.ln {
        out.push_str(FAITHFUL_LN_F64_SRC);
        out.push('\n');
    }
    if need_log10_pos {
        out.push_str(FAITHFUL_LOG10_POS_F64_SRC);
        out.push('\n');
    }
    if flags.log10 {
        out.push_str(FAITHFUL_LOG10_F64_SRC);
        out.push('\n');
    }
    if need_log2_pos {
        out.push_str(FAITHFUL_LOG2_POS_F64_SRC);
        out.push('\n');
    }
    if flags.log2 {
        out.push_str(FAITHFUL_LOG2_F64_SRC);
        out.push('\n');
    }
    if flags.tan {
        out.push_str(FAITHFUL_TAN_F64_SRC);
        out.push('\n');
    }
}

/// Generic portable FMA helper: emits hardware `vfmadd` when `HW_FMA = true` inside
/// FMA-enabled target-feature regions, and plain `a * b + c` (no `libm::fma` PLT call)
/// when `HW_FMA = false`.
#[inline(always)]
pub fn gedk_fma<const HW_FMA: bool>(a: f64, b: f64, c: f64) -> f64 {
    if HW_FMA { a.mul_add(b, c) } else { a * b + c }
}

/// Exact branchless rounding residual `a * b - p` where `p = a * b`.
#[inline(always)]
fn gedk_two_prod_err<const HW_FMA: bool>(a: f64, b: f64, p: f64) -> f64 {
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

/// Branchless, call-free faithful `exp(x)` in `f64` (`<= 2 ULP` across `[-700, 700]`).
/// Handles underflow (`x <= -745.2` -> `0.0`), subnormals down to `-745.0`, overflow
/// (`x >= 709.7827...` -> `+inf`), and exact `exp(0.0) == 1.0`.
#[inline(always)]
pub fn gedk_exp_faithful_f64<const HW_FMA: bool>(x: f64) -> f64 {
    const INV_LN2: f64 = 1.442_695_040_888_963_4_f64;
    const LN2_HI: f64 = 0.693_147_180_369_123_8_f64; // 0x3FE6_2E42_FEE0_0000 (21 trailing zeros)
    const LN2_LO: f64 = 1.908_214_929_270_587_7e-10_f64;
    const SHIFTER: f64 = 6_755_399_441_055_744.0_f64; // 1.5 * 2^52
    const SHIFTER_BITS: i64 = 0x4338_0000_0000_0000_i64;

    let xc = x.clamp(-750.0_f64, 710.0_f64);
    let z = gedk_fma::<HW_FMA>(xc, INV_LN2, SHIFTER);
    let k_f = z - SHIFTER;
    let k = (z.to_bits() as i64).wrapping_sub(SHIFTER_BITS);

    let r_hi = gedk_fma::<HW_FMA>(-k_f, LN2_HI, xc);
    let r = gedk_fma::<HW_FMA>(-k_f, LN2_LO, r_hi);

    // Degree-13 Taylor polynomial on |r| <= ln(2)/2 (truncation error < 4e-18).
    let r2 = r * r;
    let mut p_even = 2.087_675_698_786_81e-9_f64; // 1/12!
    let mut p_odd = 1.605_904_383_682_161_3e-10_f64; // 1/13!
    p_even = gedk_fma::<HW_FMA>(r2, p_even, 2.755_731_922_398_589e-7_f64); // 1/10!
    p_odd = gedk_fma::<HW_FMA>(r2, p_odd, 2.505_210_838_544_172e-8_f64); // 1/11!
    p_even = gedk_fma::<HW_FMA>(r2, p_even, 2.480_158_730_158_73e-5_f64); // 1/8!
    p_odd = gedk_fma::<HW_FMA>(r2, p_odd, 2.755_731_922_398_589_3e-6_f64); // 1/9!
    p_even = gedk_fma::<HW_FMA>(r2, p_even, 0.001_388_888_888_888_889_f64); // 1/6!
    p_odd = gedk_fma::<HW_FMA>(r2, p_odd, 0.000_198_412_698_412_698_4_f64); // 1/7!
    p_even = gedk_fma::<HW_FMA>(r2, p_even, 0.041_666_666_666_666_664_f64); // 1/4!
    p_odd = gedk_fma::<HW_FMA>(r2, p_odd, 0.008_333_333_333_333_333_f64); // 1/5!
    p_even = gedk_fma::<HW_FMA>(r2, p_even, 0.5_f64); // 1/2!
    p_odd = gedk_fma::<HW_FMA>(r2, p_odd, 0.166_666_666_666_666_66_f64); // 1/3!
    let poly_tail = gedk_fma::<HW_FMA>(r, p_odd, p_even);
    let p = 1.0_f64 + gedk_fma::<HW_FMA>(r2, poly_tail, r);

    // Split exponent so both scale factors remain normal f64s across [-750, 710].
    let k1 = k >> 1;
    let k2 = k - k1;
    let s1 = f64::from_bits(((k1 + 1023) as u64) << 52);
    let s2 = f64::from_bits(((k2 + 1023) as u64) << 52);
    (p * s1) * s2
}

/// Branchless IEEE-754 range reduction and compensated odd-series mantissa `ln` core
/// for `x > 0` finite normal. Returns `(e_f64, ln_m_hi, ln_m_lo)` such that
/// `ln(x) = e_f64 * ln(2) + ln_m_hi + ln_m_lo` with `m in [sqrt(0.5), sqrt(2))`.
#[inline(always)]
fn gedk_ln_mantissa_f64<const HW_FMA: bool>(x: f64) -> (f64, f64, f64) {
    let bits = x.to_bits();
    let e = ((bits.wrapping_sub(0x3FE6_A09E_667F_3BCD_u64)) as i64) >> 52;
    let m = f64::from_bits(bits.wrapping_sub((e as u64) << 52));

    // Exact compensated u = (m - 1) / (m + 1) so ln_m stays full precision.
    let d = m - 1.0_f64;
    let s = m + 1.0_f64;
    let v = s - m;
    let s_lo = (m - (s - v)) + (1.0_f64 - v);
    let u = d / s;
    let us = u * s;
    let us_err = gedk_two_prod_err::<HW_FMA>(u, s, us);
    let u_lo = (((d - us) - us_err) - u * s_lo) / s;

    let u2 = u * u;
    let u4 = u2 * u2;

    // 2-stream Estrin evaluation of 1/3 + u^2/5 + ... + u^18/21 on u^2 <= 0.02944.
    let mut even = 0.052_631_578_947_368_42_f64; // 1/19
    let mut odd = 0.047_619_047_619_047_616_f64; // 1/21
    even = gedk_fma::<HW_FMA>(u4, even, 0.066_666_666_666_666_67_f64); // 1/15
    odd = gedk_fma::<HW_FMA>(u4, odd, 0.058_823_529_411_764_705_f64); // 1/17
    even = gedk_fma::<HW_FMA>(u4, even, 0.090_909_090_909_090_91_f64); // 1/11
    odd = gedk_fma::<HW_FMA>(u4, odd, 0.076_923_076_923_076_93_f64); // 1/13
    even = gedk_fma::<HW_FMA>(u4, even, 0.142_857_142_857_142_85_f64); // 1/7
    odd = gedk_fma::<HW_FMA>(u4, odd, 0.111_111_111_111_111_1_f64); // 1/9
    even = gedk_fma::<HW_FMA>(u4, even, 0.333_333_333_333_333_3_f64); // 1/3
    odd = gedk_fma::<HW_FMA>(u4, odd, 0.2_f64); // 1/5
    let poly = gedk_fma::<HW_FMA>(u2, odd, even);

    let two_u = u + u;
    let two_u_lo = u_lo + u_lo;
    let tail = gedk_fma::<HW_FMA>(two_u * u2, poly, two_u_lo);
    let ln_m_hi = two_u + tail;
    let ln_m_lo = tail - (ln_m_hi - two_u);
    (e as f64, ln_m_hi, ln_m_lo)
}

/// Branchless, call-free faithful `ln(x)` for positive finite normal `x` (`<= 2 ULP`
/// across `[1e-300, 1e300]`, exact `ln(1.0) == 0.0`).
#[inline(always)]
pub fn gedk_ln_faithful_pos_f64<const HW_FMA: bool>(x: f64) -> f64 {
    const LN2_HI: f64 = 0.693_147_180_369_123_8_f64; // 0x3FE6_2E42_FEE0_0000 (21 trailing zeros)
    const LN2_LO: f64 = 1.908_214_929_270_587_7e-10_f64;
    let (e_f, ln_m_hi, ln_m_lo) = gedk_ln_mantissa_f64::<HW_FMA>(x);
    let lo = gedk_fma::<HW_FMA>(e_f, LN2_LO, ln_m_hi + ln_m_lo);
    let hi = e_f * LN2_HI;
    let s = hi + lo;
    let v = s - hi;
    let rem = (hi - (s - v)) + (lo - v);
    s + rem
}

/// Faithful `ln(x)` matching gedk semantics (`x <= 0.0` returns `0.0`).
#[inline(always)]
pub fn gedk_ln_faithful_f64<const HW_FMA: bool>(x: f64) -> f64 {
    if x > 0.0_f64 {
        gedk_ln_faithful_pos_f64::<HW_FMA>(x)
    } else {
        0.0_f64
    }
}

/// Branchless, call-free faithful `log10(x)` for positive finite normal `x` (`<= 2 ULP`
/// across `[1e-300, 1e300]`, exact `log10(1.0) == 0.0`).
#[inline(always)]
pub fn gedk_log10_faithful_pos_f64<const HW_FMA: bool>(x: f64) -> f64 {
    const LN2_HI: f64 = 0.693_147_180_369_123_8_f64;
    const LN2_LO: f64 = 1.908_214_929_270_587_7e-10_f64;
    const LOG10_E_HI: f64 = 0.434_294_481_903_251_8_f64;
    const LOG10_E_LO: f64 = 1.098_319_650_216_765e-17_f64;
    let (e_f, ln_m_hi, ln_m_lo) = gedk_ln_mantissa_f64::<HW_FMA>(x);

    // Split ln(x) into hi + lo via Knuth TwoSum before exact hi/lo scaling by log10(e).
    let ln_hi_raw = e_f * LN2_HI;
    let ln_lo_raw = gedk_fma::<HW_FMA>(e_f, LN2_LO, ln_m_hi);
    let ln_hi = ln_hi_raw + ln_lo_raw;
    let v = ln_hi - ln_hi_raw;
    let ln_lo = (ln_hi_raw - (ln_hi - v)) + (ln_lo_raw - v) + ln_m_lo;

    let p_hi = ln_hi * LOG10_E_HI;
    let p_err = gedk_two_prod_err::<HW_FMA>(ln_hi, LOG10_E_HI, p_hi);
    let p_lo = gedk_fma::<HW_FMA>(
        ln_hi,
        LOG10_E_LO,
        gedk_fma::<HW_FMA>(ln_lo, LOG10_E_HI, p_err),
    );
    p_hi + p_lo
}

/// Faithful `log10(x)` matching gedk semantics (`x <= 0.0` returns `0.0`).
#[inline(always)]
pub fn gedk_log10_faithful_f64<const HW_FMA: bool>(x: f64) -> f64 {
    if x > 0.0_f64 {
        gedk_log10_faithful_pos_f64::<HW_FMA>(x)
    } else {
        0.0_f64
    }
}

/// Branchless, call-free faithful `log2(x)` for positive finite normal `x` (`<= 2 ULP`
/// across `[1e-300, 1e300]`, exact for powers of two).
#[inline(always)]
pub fn gedk_log2_faithful_pos_f64<const HW_FMA: bool>(x: f64) -> f64 {
    const LOG2_E_HI: f64 = 1.442_695_040_888_963_4_f64;
    const LOG2_E_LO: f64 = 2.035_527_374_093_103_3e-17_f64;
    let (e_f, ln_m_hi, ln_m_lo) = gedk_ln_mantissa_f64::<HW_FMA>(x);

    let p_hi = ln_m_hi * LOG2_E_HI;
    let p_err = gedk_two_prod_err::<HW_FMA>(ln_m_hi, LOG2_E_HI, p_hi);
    let p_lo = gedk_fma::<HW_FMA>(
        ln_m_hi,
        LOG2_E_LO,
        gedk_fma::<HW_FMA>(ln_m_lo, LOG2_E_HI, p_err),
    );
    let s = e_f + p_hi;
    let v = s - e_f;
    let s_lo = (e_f - (s - v)) + (p_hi - v);
    s + (s_lo + p_lo)
}

/// Faithful `log2(x)` matching gedk semantics (`x <= 0.0` returns `0.0`).
#[inline(always)]
pub fn gedk_log2_faithful_f64<const HW_FMA: bool>(x: f64) -> f64 {
    if x > 0.0_f64 {
        gedk_log2_faithful_pos_f64::<HW_FMA>(x)
    } else {
        0.0_f64
    }
}

/// Branchless, call-free faithful `tan(x)` in `f64` (`<= 2 ULP` across `[-1e6, 1e6]`
/// away from exact poles, `<= 1 ULP` across `[0.0, 1.4]`).
/// Uses 3-part Cody-Waite reduction by `pi/2`, compensated `sin/cos` Taylor cores on
/// `|r| <= pi/4`, a branchless quadrant swap, and a single compensated reciprocal.
#[inline(always)]
pub fn gedk_tan_faithful_f64<const HW_FMA: bool>(x: f64) -> f64 {
    const INV_PI2: f64 = 0.636_619_772_367_581_4_f64;
    const PI2_HI: f64 = 1.570_796_326_734_125_6_f64; // 0x3FF9_21FB_5440_0000 (22 trailing zeros)
    const PI2_MID: f64 = 6.077_100_506_303_966e-11_f64; // 0x3DD0_B461_1A60_0000 (21 trailing zeros)
    const PI2_LO: f64 = 2.022_266_248_795_950_6e-21_f64; // 0x3BA3_198A_2E03_7073
    const SHIFTER: f64 = 6_755_399_441_055_744.0_f64; // 1.5 * 2^52

    let shifted = gedk_fma::<HW_FMA>(x, INV_PI2, SHIFTER);
    let q_bits = shifted.to_bits();
    let q = shifted - SHIFTER;

    // 3-part Cody-Waite reduction with exact Knuth TwoSum residual capture for r_lo.
    let t0 = gedk_fma::<HW_FMA>(-q, PI2_HI, x);
    let b_mid = -q * PI2_MID;
    let t1 = t0 + b_mid;
    let v1 = t1 - t0;
    let e1 = (t0 - (t1 - v1)) + (b_mid - v1);
    let b_lo = -q * PI2_LO;
    let r = t1 + b_lo;
    let v2 = r - t1;
    let e2 = (t1 - (r - v2)) + (b_lo - v2);
    let r_lo = e1 + e2;

    // Compensated sin and cos Taylor cores on |r| <= pi/4 (truncation error < 2e-18).
    let sq = r * r;
    let sq2 = sq * sq;

    let mut s_e = gedk_fma::<HW_FMA>(
        sq2,
        -7.647_163_731_819_816e-13_f64,
        -2.505_210_838_544_172e-8_f64,
    ); // -1/15!, -1/11!
    s_e = gedk_fma::<HW_FMA>(sq2, s_e, -0.000_198_412_698_412_698_4_f64); // -1/7!
    s_e = gedk_fma::<HW_FMA>(sq2, s_e, -0.166_666_666_666_666_66_f64); // -1/3!
    let mut s_o = gedk_fma::<HW_FMA>(
        sq2,
        1.605_904_383_682_161_3e-10_f64,
        2.755_731_922_398_589_3e-6_f64,
    ); // 1/13!, 1/9!
    s_o = gedk_fma::<HW_FMA>(sq2, s_o, 0.008_333_333_333_333_333_f64); // 1/5!
    let s_tail = gedk_fma::<HW_FMA>(sq, s_o, s_e);

    let mut c_e = gedk_fma::<HW_FMA>(
        sq2,
        4.779_477_332_387_385e-14_f64,
        2.087_675_698_786_81e-9_f64,
    ); // 1/16!, 1/12!
    c_e = gedk_fma::<HW_FMA>(sq2, c_e, 2.480_158_730_158_73e-5_f64); // 1/8!
    c_e = gedk_fma::<HW_FMA>(sq2, c_e, 0.041_666_666_666_666_664_f64); // 1/4!
    let mut c_o = gedk_fma::<HW_FMA>(
        sq2,
        -1.147_074_559_772_972_5e-11_f64,
        -2.755_731_922_398_589e-7_f64,
    ); // -1/14!, -1/10!
    c_o = gedk_fma::<HW_FMA>(sq2, c_o, -0.001_388_888_888_888_889_f64); // -1/6!
    let c_tail = gedk_fma::<HW_FMA>(sq, c_o, c_e);

    let h_cos = gedk_fma::<HW_FMA>(-0.5_f64, sq, 1.0_f64);
    let l_cos = gedk_fma::<HW_FMA>(-0.5_f64, sq, 1.0_f64 - h_cos);
    let c_t = gedk_fma::<HW_FMA>(sq2, c_tail, l_cos);
    let c0 = h_cos + c_t;
    let s_t = (r * sq) * s_tail;
    let s0 = r + s_t;

    let s_lo = gedk_fma::<HW_FMA>(r_lo, c0, s_t - (s0 - r));
    let c_lo = gedk_fma::<HW_FMA>(-r_lo, s0, c_t - (c0 - h_cos));

    // Branchless quadrant swap: even -> (s0, s_lo)/(c0, c_lo), odd -> (-c0, -c_lo)/(s0, s_lo).
    let odd_mask = (0_u64).wrapping_sub(q_bits & 1);
    let n_hi = f64::from_bits((s0.to_bits() & !odd_mask) | ((-c0).to_bits() & odd_mask));
    let n_lo = f64::from_bits((s_lo.to_bits() & !odd_mask) | ((-c_lo).to_bits() & odd_mask));
    let d_hi = f64::from_bits((c0.to_bits() & !odd_mask) | (s0.to_bits() & odd_mask));
    let d_lo = f64::from_bits((c_lo.to_bits() & !odd_mask) | (s_lo.to_bits() & odd_mask));

    // Single reciprocal with compensated residual (<= 1 ULP for both HW_FMA=true/false).
    let recip = 1.0_f64 / d_hi;
    let q0 = n_hi * recip;
    let p_qd = q0 * d_hi;
    let prod_err = gedk_two_prod_err::<HW_FMA>(q0, d_hi, p_qd);
    let rem = ((n_hi - p_qd) - prod_err) + gedk_fma::<HW_FMA>(-q0, d_lo, n_lo);
    gedk_fma::<HW_FMA>(rem, recip, q0)
}
