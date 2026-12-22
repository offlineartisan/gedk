use std::process::Command;

use gedk_fx_compiler::functional::faithful_math::{
    FaithfulMathFlags, emit_faithful_math_prelude, gedk_exp_faithful_f64, gedk_ln_faithful_f64,
    gedk_ln_faithful_pos_f64, gedk_log2_faithful_f64, gedk_log2_faithful_pos_f64,
    gedk_log10_faithful_f64, gedk_log10_faithful_pos_f64, gedk_tan_faithful_f64,
};

fn ulp_diff(a: f64, b: f64) -> u64 {
    if a == b {
        return 0;
    }
    if a.is_nan() || b.is_nan() {
        return u64::MAX;
    }
    if a.is_sign_positive() != b.is_sign_positive() {
        if a == 0.0 && b == 0.0 {
            return 0;
        }
        return u64::MAX;
    }
    a.to_bits().abs_diff(b.to_bits())
}

fn rel_diff(got: f64, expected: f64) -> f64 {
    if got == expected {
        0.0
    } else if expected == 0.0 {
        got.abs()
    } else {
        (got - expected).abs() / expected.abs()
    }
}

#[derive(Default)]
struct Stats {
    max_ulp: u64,
    max_rel: f64,
    worst_ulp_x: f64,
    worst_rel_x: f64,
}

impl Stats {
    fn record(&mut self, x: f64, got: f64, expected: f64) {
        let u = ulp_diff(got, expected);
        let r = rel_diff(got, expected);
        if u > self.max_ulp {
            self.max_ulp = u;
            self.worst_ulp_x = x;
        }
        if r > self.max_rel {
            self.max_rel = r;
            self.worst_rel_x = x;
        }
    }
}

fn check_exp<const HW_FMA: bool>(label: &str) {
    let mut s = Stats::default();
    let n = 200_000;
    for i in 0..=n {
        let x = -700.0 + (1400.0 * (i as f64)) / (n as f64);
        s.record(x, gedk_exp_faithful_f64::<HW_FMA>(x), x.exp());
    }
    // Fine grid around 0 and near subnormal/overflow boundaries.
    for i in -10_000..=10_000 {
        let x = (i as f64) * 1e-4;
        s.record(x, gedk_exp_faithful_f64::<HW_FMA>(x), x.exp());
    }
    println!(
        "exp[{label}]: max_ulp={} (at x={}) max_rel={:.3e} (at x={})",
        s.max_ulp, s.worst_ulp_x, s.max_rel, s.worst_rel_x
    );
    assert!(
        s.max_ulp <= 2,
        "exp[{label}] max_ulp={} at x={}",
        s.max_ulp,
        s.worst_ulp_x
    );
    assert!(
        s.max_rel <= 1e-14,
        "exp[{label}] max_rel={} at x={}",
        s.max_rel,
        s.worst_rel_x
    );

    // Exact/boundary checks.
    assert_eq!(gedk_exp_faithful_f64::<HW_FMA>(0.0), 1.0);
    assert_eq!(gedk_exp_faithful_f64::<HW_FMA>(-746.0), 0.0);
    assert_eq!(gedk_exp_faithful_f64::<HW_FMA>(-750.0), 0.0);
    assert_eq!(gedk_exp_faithful_f64::<HW_FMA>(-1e6), 0.0);
    assert_eq!(gedk_exp_faithful_f64::<HW_FMA>(f64::NEG_INFINITY), 0.0);
    assert_eq!(gedk_exp_faithful_f64::<HW_FMA>(709.79), f64::INFINITY);
    assert_eq!(gedk_exp_faithful_f64::<HW_FMA>(710.0), f64::INFINITY);
    assert_eq!(gedk_exp_faithful_f64::<HW_FMA>(1e6), f64::INFINITY);
    assert_eq!(
        gedk_exp_faithful_f64::<HW_FMA>(f64::INFINITY),
        f64::INFINITY
    );

    // Subnormal region down to -745.0.
    for k in 0..=360 {
        let x = -709.0 - (k as f64) * 0.1;
        let got = gedk_exp_faithful_f64::<HW_FMA>(x);
        let expected = x.exp();
        let u = ulp_diff(got, expected);
        assert!(
            u <= 2,
            "exp[{label}] subnormal x={x}: got={got:e} exp={expected:e} ulp={u}"
        );
    }
}

fn check_logs<const HW_FMA: bool>(label: &str) {
    let mut s_ln = Stats::default();
    let mut s_log10 = Stats::default();
    let mut s_log2 = Stats::default();

    // Log-spaced sweep across [1e-300, 1e300].
    let n = 200_000;
    for i in 0..=n {
        let e = -300.0 + (600.0 * (i as f64)) / (n as f64);
        let x = 10.0_f64.powf(e);
        if x > 0.0 && x.is_finite() {
            s_ln.record(x, gedk_ln_faithful_pos_f64::<HW_FMA>(x), x.ln());
            s_log10.record(x, gedk_log10_faithful_pos_f64::<HW_FMA>(x), x.log10());
            s_log2.record(x, gedk_log2_faithful_pos_f64::<HW_FMA>(x), x.log2());
        }
    }
    // Dense sweep around 1.0 (including [sqrt(0.5), sqrt(2)) boundary).
    for i in 0..=50_000 {
        let x = 0.5 + (2.0 * (i as f64)) / 50_000.0;
        s_ln.record(x, gedk_ln_faithful_pos_f64::<HW_FMA>(x), x.ln());
        s_log10.record(x, gedk_log10_faithful_pos_f64::<HW_FMA>(x), x.log10());
        s_log2.record(x, gedk_log2_faithful_pos_f64::<HW_FMA>(x), x.log2());
    }
    // Very close to 1.0.
    for i in -1_000..=1_000 {
        if i == 0 {
            continue;
        }
        let x = 1.0 + (i as f64) * 1e-12;
        s_ln.record(x, gedk_ln_faithful_pos_f64::<HW_FMA>(x), x.ln());
        s_log10.record(x, gedk_log10_faithful_pos_f64::<HW_FMA>(x), x.log10());
        s_log2.record(x, gedk_log2_faithful_pos_f64::<HW_FMA>(x), x.log2());
    }
    // Exact powers of 2 and 10.
    for p in -990..=990 {
        let x = 2.0_f64.powi(p);
        assert_eq!(gedk_log2_faithful_pos_f64::<HW_FMA>(x), p as f64);
        s_ln.record(x, gedk_ln_faithful_pos_f64::<HW_FMA>(x), x.ln());
        s_log10.record(x, gedk_log10_faithful_pos_f64::<HW_FMA>(x), x.log10());
    }
    for p in -300..=300 {
        let x = 10.0_f64.powi(p);
        s_log10.record(x, gedk_log10_faithful_pos_f64::<HW_FMA>(x), x.log10());
    }

    println!(
        "ln_pos[{label}]: max_ulp={} (at x={:e}) max_rel={:.3e} (at x={:e})",
        s_ln.max_ulp, s_ln.worst_ulp_x, s_ln.max_rel, s_ln.worst_rel_x
    );
    println!(
        "log10_pos[{label}]: max_ulp={} (at x={:e}) max_rel={:.3e} (at x={:e})",
        s_log10.max_ulp, s_log10.worst_ulp_x, s_log10.max_rel, s_log10.worst_rel_x
    );
    println!(
        "log2_pos[{label}]: max_ulp={} (at x={:e}) max_rel={:.3e} (at x={:e})",
        s_log2.max_ulp, s_log2.worst_ulp_x, s_log2.max_rel, s_log2.worst_rel_x
    );

    assert!(
        s_ln.max_ulp <= 2,
        "ln_pos[{label}] max_ulp={} at x={:e}",
        s_ln.max_ulp,
        s_ln.worst_ulp_x
    );
    assert!(
        s_log10.max_ulp <= 2,
        "log10_pos[{label}] max_ulp={} at x={:e}",
        s_log10.max_ulp,
        s_log10.worst_ulp_x
    );
    assert!(
        s_log2.max_ulp <= 2,
        "log2_pos[{label}] max_ulp={} at x={:e}",
        s_log2.max_ulp,
        s_log2.worst_ulp_x
    );

    // Exact 1.0 & non-positive wrapper semantics.
    assert_eq!(gedk_ln_faithful_pos_f64::<HW_FMA>(1.0), 0.0);
    assert_eq!(gedk_log10_faithful_pos_f64::<HW_FMA>(1.0), 0.0);
    assert_eq!(gedk_log2_faithful_pos_f64::<HW_FMA>(1.0), 0.0);
    for bad in [0.0, -0.0, -1.0, -1e100, f64::NEG_INFINITY, f64::NAN] {
        assert_eq!(gedk_ln_faithful_f64::<HW_FMA>(bad), 0.0);
        assert_eq!(gedk_log10_faithful_f64::<HW_FMA>(bad), 0.0);
        assert_eq!(gedk_log2_faithful_f64::<HW_FMA>(bad), 0.0);
    }
    assert_eq!(
        gedk_ln_faithful_f64::<HW_FMA>(10.0),
        gedk_ln_faithful_pos_f64::<HW_FMA>(10.0)
    );
    assert_eq!(
        gedk_log10_faithful_f64::<HW_FMA>(10.0),
        gedk_log10_faithful_pos_f64::<HW_FMA>(10.0)
    );
    assert_eq!(
        gedk_log2_faithful_f64::<HW_FMA>(10.0),
        gedk_log2_faithful_pos_f64::<HW_FMA>(10.0)
    );
}

fn check_tan<const HW_FMA: bool>(label: &str) {
    // 1. ZDF SVF cutoff domain [0.0, 1.4]: <= 1 ULP.
    let mut s_svf = Stats::default();
    let n_svf = 200_000;
    for i in 0..=n_svf {
        let x = 1.4 * (i as f64) / (n_svf as f64);
        s_svf.record(x, gedk_tan_faithful_f64::<HW_FMA>(x), x.tan());
    }
    println!(
        "tan_svf[{label}]: max_ulp={} (at x={}) max_rel={:.3e} (at x={})",
        s_svf.max_ulp, s_svf.worst_ulp_x, s_svf.max_rel, s_svf.worst_rel_x
    );
    assert!(
        s_svf.max_ulp <= 1,
        "tan_svf[{label}] max_ulp={} at x={}",
        s_svf.max_ulp,
        s_svf.worst_ulp_x
    );

    // 2. Broad range [-1e6, 1e6] away from exact poles: <= 2 ULP.
    let mut s_wide = Stats::default();
    let n_wide = 200_000;
    for i in 0..=n_wide {
        let x = -1e6 + (2e6 * (i as f64)) / (n_wide as f64);
        let dist_pole = ((x - std::f64::consts::FRAC_PI_2).rem_euclid(std::f64::consts::PI)
            - std::f64::consts::FRAC_PI_2)
            .abs();
        if dist_pole < 1e-6 {
            continue;
        }
        s_wide.record(x, gedk_tan_faithful_f64::<HW_FMA>(x), x.tan());
    }
    // Near-pole samples across quadrants up to +/- 1e6.
    for k in [-318_309_i64, -1000, -10, -1, 0, 1, 10, 1000, 318_309] {
        let pole = (k as f64 + 0.5) * std::f64::consts::PI;
        for delta in [-1e-3, -1e-5, -1e-6, 1e-6, 1e-5, 1e-3] {
            let x = pole + delta;
            s_wide.record(x, gedk_tan_faithful_f64::<HW_FMA>(x), x.tan());
        }
    }
    println!(
        "tan_wide[{label}]: max_ulp={} (at x={}) max_rel={:.3e} (at x={})",
        s_wide.max_ulp, s_wide.worst_ulp_x, s_wide.max_rel, s_wide.worst_rel_x
    );
    assert!(
        s_wide.max_ulp <= 2,
        "tan_wide[{label}] max_ulp={} at x={}",
        s_wide.max_ulp,
        s_wide.worst_ulp_x
    );

    assert_eq!(gedk_tan_faithful_f64::<HW_FMA>(0.0), 0.0);
    // f64::consts::FRAC_PI_2 (not an exact pole in binary64).
    let fp2 = std::f64::consts::FRAC_PI_2;
    assert!(ulp_diff(gedk_tan_faithful_f64::<HW_FMA>(fp2), fp2.tan()) <= 2);
}

#[test]
fn exp_accuracy_hw_fma_and_scalar() {
    check_exp::<true>("HW_FMA=true");
    check_exp::<false>("HW_FMA=false");
}

#[test]
fn log_accuracy_hw_fma_and_scalar() {
    check_logs::<true>("HW_FMA=true");
    check_logs::<false>("HW_FMA=false");
}

#[test]
fn tan_accuracy_hw_fma_and_scalar() {
    check_tan::<true>("HW_FMA=true");
    check_tan::<false>("HW_FMA=false");
}

#[test]
fn emitted_prelude_compiles_cleanly_with_all_flags() {
    let flags = FaithfulMathFlags {
        fma: true,
        exp: true,
        ln: true,
        ln_pos: true,
        log10: true,
        log10_pos: true,
        log2: true,
        log2_pos: true,
        tan: true,
    };
    let mut prelude = String::new();
    emit_faithful_math_prelude(flags, &mut prelude);
    assert!(!prelude.is_empty());

    let dir = tempfile::tempdir().expect("tempdir");
    let src_path = dir.path().join("faithful_prelude.rs");
    let out_path = dir.path().join("libfaithful_prelude.rlib");
    std::fs::write(&src_path, &prelude).expect("write prelude");

    let output = Command::new("rustc")
        .args([
            "--edition",
            "2024",
            "--crate-type",
            "lib",
            "-C",
            "opt-level=3",
            "-D",
            "warnings",
        ])
        .arg(&src_path)
        .arg("-o")
        .arg(&out_path)
        .output()
        .expect("run rustc");

    assert!(
        output.status.success(),
        "rustc failed:\nstdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
}
