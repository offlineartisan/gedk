use std::path::PathBuf;

use gedk_fx_conformance::runner::{measure_fundamental_hz, samples_match};
use gedk_fx_conformance::{RunOptions, default_suite_dir, run_all};

#[test]
fn fundamental_hz_estimator_matches_pure_sine() {
    let sr = 48_000.0;
    let freq = 440.0;
    let n = 2400;
    let samples: Vec<f64> = (0..n)
        .map(|i| (2.0 * std::f64::consts::PI * freq * (i as f64 / sr)).sin())
        .collect();
    let est = measure_fundamental_hz(&samples, sr, freq).expect("estimated frequency");
    let cents = (1200.0 * (est / freq).log2()).abs();
    assert!(cents < 1.0, "expected <1 cent error, got {cents} (est={est})");
}

#[test]
fn samples_match_handles_special_floats() {
    assert!(samples_match(f64::NAN, f64::NAN, 1e-9));
    assert!(samples_match(f64::INFINITY, f64::INFINITY, 1e-9));
    assert!(samples_match(f64::NEG_INFINITY, f64::NEG_INFINITY, 1e-9));
    assert!(!samples_match(f64::INFINITY, f64::NEG_INFINITY, 1e-9));
    assert!(!samples_match(f64::NAN, 0.0, 1e-9));
}

#[test]
fn missing_conformance_directory_returns_error() {
    let missing = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../nonexistent-conformance-dir");
    let err = run_all(&missing, &RunOptions::default())
        .expect_err("missing suite directory must fail rather than pass silently");
    assert!(err.contains("index.json"), "unexpected error: {err}");
}

#[test]
fn gedk_fx_spec_conformance_suite_passes_core_dsp_midi() {
    let suite_dir = std::env::var("GEDK_FX_SPEC_CONFORMANCE_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|_| default_suite_dir());
    let report = run_all(&suite_dir, &RunOptions::default())
        .unwrap_or_else(|e| panic!("failed to run conformance suite at {}: {e}", suite_dir.display()));
    eprintln!("{}", report.format_summary());
    assert_eq!(report.total_failed(), 0, "conformance suite failures:\n{}", report.format_summary());
    assert_eq!(report.diagnostics.totals.passed, 16);
    assert_eq!(report.diagnostics.totals.skipped, 2);
    assert_eq!(report.descriptors.totals.passed, 3);
    assert_eq!(report.descriptors.totals.skipped, 1);
    assert_eq!(report.behavioral.totals.passed, 126);
    assert_eq!(report.behavioral.totals.skipped, 0);
}
