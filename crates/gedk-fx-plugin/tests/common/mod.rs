//! Shared helpers for the plug-in integration tests.
#![allow(dead_code)]

pub mod clap;
pub mod lv2;

use std::ffi::c_void;
use std::path::PathBuf;

use libloading::Library;

pub fn examples_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../examples")
}

/// Cache shared by every test: AU SDK sources and one Cargo target directory.
pub fn shared_cache_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../target/gedk-fx-plugin-test-cache")
}

pub fn stereo_signal(frames: usize) -> Vec<Vec<f64>> {
    let mut left = Vec::with_capacity(frames);
    let mut right = Vec::with_capacity(frames);
    for i in 0..frames {
        let t = i as f64 / 48_000.0;
        left.push(
            0.6 * (2.0 * std::f64::consts::PI * 220.0 * t).sin()
                + 0.25 * (2.0 * std::f64::consts::PI * 3500.0 * t).sin(),
        );
        right.push(
            0.5 * (2.0 * std::f64::consts::PI * 440.0 * t).cos()
                + 0.3 * (2.0 * std::f64::consts::PI * 6000.0 * t).sin(),
        );
    }
    vec![left, right]
}

/// Rounds a signal through `f32` like the 32-bit buffers that hosts pass.
pub fn as_f32_signal(signal: &[Vec<f64>]) -> Vec<Vec<f64>> {
    signal
        .iter()
        .map(|c| c.iter().map(|&v| f64::from(v as f32)).collect())
        .collect()
}

/// Plug-in hosts pass 32-bit buffers. Outputs match `gedk-ysfx-host` to `f32`
/// precision (about 1e-7 relative) plus `f32` parameter rounding.
pub const F32_TOL: f64 = 2e-6;

pub fn assert_audio_close(expected: &[Vec<f64>], actual: &[Vec<f64>], tol: f64, label: &str) {
    assert_eq!(expected.len(), actual.len(), "{label}: channel count");
    for (ch, (e, a)) in expected.iter().zip(actual).enumerate() {
        assert_eq!(e.len(), a.len(), "{label}: ch {ch} length");
        for (i, (&ev, &av)) in e.iter().zip(a).enumerate() {
            let diff = (ev - av).abs();
            assert!(
                diff <= tol && ev.is_finite() && av.is_finite(),
                "{label}: ch {ch} sample {i}: expected {ev}, got {av}, diff {diff} (tol {tol})"
            );
        }
    }
}

/// `gedk_fx_inspector_*` exports of a binary built with `enable_test_inspector`.
pub struct Inspector<'a> {
    lib: &'a Library,
}

impl<'a> Inspector<'a> {
    pub fn new(lib: &'a Library) -> Self {
        assert!(
            exports_inspector(lib),
            "binary must export gedk_fx_inspector_* when built with enable_test_inspector"
        );
        Self { lib }
    }

    fn sym<T: Copy>(&self, name: &[u8]) -> T {
        unsafe { *self.lib.get::<T>(name).expect("inspector symbol") }
    }

    /// Index of the most recently created live instance.
    pub fn last(&self) -> u32 {
        let count: extern "C" fn() -> u32 = self.sym(b"gedk_fx_inspector_instance_count\0");
        let n = count();
        assert!(n > 0, "no live plug-in instance");
        n - 1
    }

    pub fn probe_count(&self, i: u32) -> u32 {
        let f: extern "C" fn(u32) -> u32 = self.sym(b"gedk_fx_inspector_probe_count\0");
        f(i)
    }

    pub fn probe(&self, i: u32, idx: u32) -> Option<f64> {
        let f: unsafe extern "C" fn(u32, u32, *mut f64) -> bool =
            self.sym(b"gedk_fx_inspector_probe_value\0");
        let mut v = 0.0;
        unsafe { f(i, idx, &mut v) }.then_some(v)
    }

    pub fn param(&self, i: u32, idx: u32) -> Option<f64> {
        let f: unsafe extern "C" fn(u32, u32, *mut f64) -> bool =
            self.sym(b"gedk_fx_inspector_param\0");
        let mut v = 0.0;
        unsafe { f(i, idx, &mut v) }.then_some(v)
    }

    pub fn display_count(&self, i: u32) -> u32 {
        let f: extern "C" fn(u32) -> u32 = self.sym(b"gedk_fx_inspector_display_count\0");
        f(i)
    }

    pub fn display(&self, i: u32, idx: u32, len: usize) -> Vec<f64> {
        let f: unsafe extern "C" fn(u32, u32, *mut f64, u32) -> u32 =
            self.sym(b"gedk_fx_inspector_display_read\0");
        let mut buf = vec![0.0; len];
        let n = unsafe { f(i, idx, buf.as_mut_ptr(), len as u32) } as usize;
        buf.truncate(n);
        buf
    }

    pub fn render(&self, i: u32) -> Option<(u32, u32)> {
        let f: unsafe extern "C" fn(u32, *mut u32, *mut u32) -> bool =
            self.sym(b"gedk_fx_inspector_render\0");
        let (mut w, mut h) = (0, 0);
        unsafe { f(i, &mut w, &mut h) }.then_some((w, h))
    }

    pub fn mouse(&self, i: u32, x: i32, y: i32, buttons: u32) -> bool {
        let f: extern "C" fn(u32, u32, i32, i32, u32, f64, f64) -> bool =
            self.sym(b"gedk_fx_inspector_mouse\0");
        f(i, 0, x, y, buttons, 0.0, 0.0)
    }

    /// Drains panel gestures as `(kind, param, value)`, where kind 0, 1, and 2
    /// mean start, change, and end.
    pub fn gestures(&self, i: u32) -> Vec<(u32, u32, f64)> {
        let f: unsafe extern "C" fn(u32, *mut u32, *mut u32, *mut f64) -> bool =
            self.sym(b"gedk_fx_inspector_pop_gesture\0");
        let mut out = Vec::new();
        let (mut k, mut p, mut v) = (0, 0, 0.0);
        while unsafe { f(i, &mut k, &mut p, &mut v) } {
            out.push((k, p, v));
        }
        out
    }

    pub fn audio_allocs(&self) -> u64 {
        let f: extern "C" fn() -> u64 = self.sym(b"gedk_fx_inspector_audio_allocs\0");
        f()
    }

    pub fn reset_audio_allocs(&self) {
        let f: extern "C" fn() = self.sym(b"gedk_fx_inspector_reset_audio_allocs\0");
        f()
    }
}

pub fn exports_inspector(lib: &Library) -> bool {
    unsafe { lib.get::<*const c_void>(b"gedk_fx_inspector_instance_count\0") }.is_ok()
}

pub fn find_in_path(tool: &str) -> Option<PathBuf> {
    let path_var = std::env::var_os("PATH")?;
    std::env::split_paths(&path_var).find_map(|dir| {
        let candidate = dir.join(tool);
        if candidate.is_file() {
            return Some(candidate);
        }
        let exe = dir.join(format!("{tool}.exe"));
        exe.is_file().then_some(exe)
    })
}
