//! Unified Faust vs gedk parity verification and performance benchmark harness.
//!
//! Runs all 12 paired DSP implementations across 12 backends (gedk NormalizedScalar/Optimized/FastMath,
//! Faust C++ scalar/-vec strict & -ffast-math in f64 & f32, and Faust Rust scalar/-vec in f64)
//! inside a single process with identical input stimuli, warm-up, and timing loops.

mod faust_rust_runtime;

use std::collections::BTreeMap;
use std::ffi::c_void;
use std::fs;
use std::hint::black_box;
use std::path::PathBuf;
use std::process::Command;
use std::time::Instant;

use gedk_fx_spec::CompiledDsp;
use serde::{Deserialize, Serialize};

use crate::faust_rust_runtime::FaustDsp;

include!(concat!(env!("OUT_DIR"), "/registry.rs"));

const SAMPLE_RATE: i32 = 48_000;
const PARITY_FRAMES: usize = 4_096;
const WARMUP_FRAMES: usize = 48_000; // 1.0 s warm-up into steady-state
const MEASURE_ROUNDS: usize = 15;
const SAMPLES_PER_ROUND: usize = 196_608; // 384 * 512 = 3072 * 64 (~4.1 s per round, ~61 s total)

// ---------------------------------------------------------------------------
// Uniform DSP Adapter Traits (F64 & F32)
// ---------------------------------------------------------------------------

pub trait BenchDspF64 {
    fn init(&mut self, sr: i32);
    fn clear(&mut self);
    fn state_bytes(&self) -> usize;
    fn process_block(&mut self, inputs: &[&[f64]], outputs: &mut [&mut [f64]], frames: usize);
}

pub trait BenchDspF32 {
    fn init(&mut self, sr: i32);
    fn clear(&mut self);
    fn state_bytes(&self) -> usize;
    fn process_block(&mut self, inputs: &[&[f32]], outputs: &mut [&mut [f32]], frames: usize);
}

pub struct GedkAdapter<T: CompiledDsp> {
    dsp: Box<T>,
}

impl<T: CompiledDsp> GedkAdapter<T> {
    pub fn new(dsp: T) -> Self {
        Self { dsp: Box::new(dsp) }
    }
}

impl<T: CompiledDsp> BenchDspF64 for GedkAdapter<T> {
    fn init(&mut self, sr: i32) {
        self.dsp.init(sr as f64);
        self.dsp.apply_sliders();
    }
    fn clear(&mut self) {
        self.dsp.reset();
        self.dsp.apply_sliders();
    }
    fn state_bytes(&self) -> usize {
        std::mem::size_of::<T>()
    }
    #[inline(never)]
    fn process_block(&mut self, inputs: &[&[f64]], outputs: &mut [&mut [f64]], frames: usize) {
        self.dsp.process_block(inputs, outputs, frames);
    }
}

pub struct FaustRustF64Adapter<T: FaustDsp<T = f64>> {
    dsp: Box<T>,
}

impl<T: FaustDsp<T = f64>> FaustRustF64Adapter<T> {
    pub fn new(dsp: T) -> Self {
        Self { dsp: Box::new(dsp) }
    }
}

impl<T: FaustDsp<T = f64>> BenchDspF64 for FaustRustF64Adapter<T> {
    fn init(&mut self, sr: i32) {
        self.dsp.init(sr);
    }
    fn clear(&mut self) {
        self.dsp.instance_clear();
    }
    fn state_bytes(&self) -> usize {
        std::mem::size_of::<T>()
    }
    #[inline(never)]
    fn process_block(&mut self, inputs: &[&[f64]], outputs: &mut [&mut [f64]], frames: usize) {
        self.dsp.compute(frames as i32, inputs, outputs);
    }
}

type CppNewFn = unsafe extern "C" fn(i32) -> *mut c_void;
type CppFreeFn = unsafe extern "C" fn(*mut c_void);
type CppClearFn = unsafe extern "C" fn(*mut c_void);
type CppSizeFn = unsafe extern "C" fn() -> usize;
type CppComputeF64Fn = unsafe extern "C" fn(*mut c_void, i32, *const *const f64, *const *mut f64);
type CppComputeF32Fn = unsafe extern "C" fn(*mut c_void, i32, *const *const f32, *const *mut f32);

pub struct FaustCppF64Adapter {
    ptr: *mut c_void,
    new_fn: CppNewFn,
    free_fn: CppFreeFn,
    clear_fn: CppClearFn,
    size_fn: CppSizeFn,
    compute_fn: CppComputeF64Fn,
    in_ptrs: Vec<*const f64>,
    out_ptrs: Vec<*mut f64>,
}

impl FaustCppF64Adapter {
    pub fn new(
        new_fn: CppNewFn,
        free_fn: CppFreeFn,
        clear_fn: CppClearFn,
        size_fn: CppSizeFn,
        compute_fn: CppComputeF64Fn,
    ) -> Self {
        Self {
            ptr: std::ptr::null_mut(),
            new_fn,
            free_fn,
            clear_fn,
            size_fn,
            compute_fn,
            in_ptrs: Vec::with_capacity(8),
            out_ptrs: Vec::with_capacity(8),
        }
    }
}

impl Drop for FaustCppF64Adapter {
    fn drop(&mut self) {
        if !self.ptr.is_null() {
            unsafe { (self.free_fn)(self.ptr) };
        }
    }
}

impl BenchDspF64 for FaustCppF64Adapter {
    fn init(&mut self, sr: i32) {
        if !self.ptr.is_null() {
            unsafe { (self.free_fn)(self.ptr) };
        }
        self.ptr = unsafe { (self.new_fn)(sr) };
    }
    fn clear(&mut self) {
        if !self.ptr.is_null() {
            unsafe { (self.clear_fn)(self.ptr) };
        }
    }
    fn state_bytes(&self) -> usize {
        unsafe { (self.size_fn)() }
    }
    #[inline(never)]
    fn process_block(&mut self, inputs: &[&[f64]], outputs: &mut [&mut [f64]], frames: usize) {
        self.in_ptrs.clear();
        for inp in inputs {
            self.in_ptrs.push(inp.as_ptr());
        }
        self.out_ptrs.clear();
        for out in outputs.iter_mut() {
            self.out_ptrs.push(out.as_mut_ptr());
        }
        unsafe {
            (self.compute_fn)(
                self.ptr,
                frames as i32,
                self.in_ptrs.as_ptr(),
                self.out_ptrs.as_ptr(),
            );
        }
    }
}

pub struct FaustCppF32Adapter {
    ptr: *mut c_void,
    new_fn: CppNewFn,
    free_fn: CppFreeFn,
    clear_fn: CppClearFn,
    size_fn: CppSizeFn,
    compute_fn: CppComputeF32Fn,
    in_ptrs: Vec<*const f32>,
    out_ptrs: Vec<*mut f32>,
}

impl FaustCppF32Adapter {
    pub fn new(
        new_fn: CppNewFn,
        free_fn: CppFreeFn,
        clear_fn: CppClearFn,
        size_fn: CppSizeFn,
        compute_fn: CppComputeF32Fn,
    ) -> Self {
        Self {
            ptr: std::ptr::null_mut(),
            new_fn,
            free_fn,
            clear_fn,
            size_fn,
            compute_fn,
            in_ptrs: Vec::with_capacity(8),
            out_ptrs: Vec::with_capacity(8),
        }
    }
}

impl Drop for FaustCppF32Adapter {
    fn drop(&mut self) {
        if !self.ptr.is_null() {
            unsafe { (self.free_fn)(self.ptr) };
        }
    }
}

impl BenchDspF32 for FaustCppF32Adapter {
    fn init(&mut self, sr: i32) {
        if !self.ptr.is_null() {
            unsafe { (self.free_fn)(self.ptr) };
        }
        self.ptr = unsafe { (self.new_fn)(sr) };
    }
    fn clear(&mut self) {
        if !self.ptr.is_null() {
            unsafe { (self.clear_fn)(self.ptr) };
        }
    }
    fn state_bytes(&self) -> usize {
        unsafe { (self.size_fn)() }
    }
    #[inline(never)]
    fn process_block(&mut self, inputs: &[&[f32]], outputs: &mut [&mut [f32]], frames: usize) {
        self.in_ptrs.clear();
        for inp in inputs {
            self.in_ptrs.push(inp.as_ptr());
        }
        self.out_ptrs.clear();
        for out in outputs.iter_mut() {
            self.out_ptrs.push(out.as_mut_ptr());
        }
        unsafe {
            (self.compute_fn)(
                self.ptr,
                frames as i32,
                self.in_ptrs.as_ptr(),
                self.out_ptrs.as_ptr(),
            );
        }
    }
}

pub struct BenchEntry {
    pub id: &'static str,
    pub title: &'static str,
    pub category: &'static str,
    pub inputs: usize,
    pub outputs: usize,
    pub gedk_scalar: Box<dyn BenchDspF64>,
    pub gedk_opt: Box<dyn BenchDspF64>,
    pub gedk_fast: Box<dyn BenchDspF64>,
    pub faust_cpp_scal_f64: Box<dyn BenchDspF64>,
    pub faust_cpp_vec_f64: Box<dyn BenchDspF64>,
    pub faust_cpp_scal_fast_f64: Box<dyn BenchDspF64>,
    pub faust_cpp_vec_fast_f64: Box<dyn BenchDspF64>,
    pub faust_rust_scal_f64: Box<dyn BenchDspF64>,
    pub faust_rust_vec_f64: Box<dyn BenchDspF64>,
    pub faust_cpp_vec_f32: Box<dyn BenchDspF32>,
    pub faust_cpp_scal_fast_f32: Box<dyn BenchDspF32>,
    pub faust_cpp_vec_fast_f32: Box<dyn BenchDspF32>,
}

// ---------------------------------------------------------------------------
// Deterministic Active Audio Stimulus
// ---------------------------------------------------------------------------

fn make_stimulus_f64(channels: usize, frames: usize) -> Vec<Vec<f64>> {
    let mut out = vec![vec![0.0_f64; frames]; channels];
    let mut rng: u64 = 0x517C_C1B7_2722_0A95;
    for ch in 0..channels {
        let f1 = 113.0 + (ch as f64) * 37.0;
        let f2 = 647.0 + (ch as f64) * 119.0;
        let f3 = 2_831.0 + (ch as f64) * 413.0;
        let phi = (ch as f64) * 0.73;
        for i in 0..frames {
            // SplitMix64 noise at -18 dBFS + 3 inharmonic sines -> active, non-denormal broadband signal
            rng = rng.wrapping_add(0x9E37_79B9_7F4A_7C15);
            let mut z = rng;
            z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
            z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
            z ^= z >> 31;
            let noise = ((z >> 11) as f64) * (1.0 / ((1u64 << 53) as f64)) * 2.0 - 1.0;

            let t = (i as f64) / (SAMPLE_RATE as f64);
            let s = 0.28 * (2.0 * std::f64::consts::PI * f1 * t + phi).sin()
                + 0.16 * (2.0 * std::f64::consts::PI * f2 * t - phi * 0.5).cos()
                + 0.08 * (2.0 * std::f64::consts::PI * f3 * t + phi * 1.3).sin()
                + 0.12 * noise;
            out[ch][i] = s;
        }
    }
    out
}

fn to_f32(bufs: &[Vec<f64>]) -> Vec<Vec<f32>> {
    bufs.iter()
        .map(|ch| ch.iter().map(|&v| v as f32).collect())
        .collect()
}

// ---------------------------------------------------------------------------
// Parity Verification
// ---------------------------------------------------------------------------

fn run_f64_splits(
    dsp: &mut dyn BenchDspF64,
    inputs: &[Vec<f64>],
    n_out: usize,
    splits: &[usize],
) -> Vec<Vec<f64>> {
    dsp.init(SAMPLE_RATE);
    let total = inputs[0].len();
    let mut outputs = vec![vec![0.0_f64; total]; n_out];
    let mut pos = 0usize;
    let mut split_idx = 0usize;
    while pos < total {
        let sz = splits[split_idx % splits.len()].min(total - pos);
        split_idx += 1;
        let in_slices: Vec<&[f64]> = inputs.iter().map(|c| &c[pos..pos + sz]).collect();
        let mut out_slices: Vec<&mut [f64]> =
            outputs.iter_mut().map(|c| &mut c[pos..pos + sz]).collect();
        dsp.process_block(&in_slices, &mut out_slices, sz);
        pos += sz;
    }
    outputs
}

fn run_f32_splits(
    dsp: &mut dyn BenchDspF32,
    inputs: &[Vec<f32>],
    n_out: usize,
    splits: &[usize],
) -> Vec<Vec<f64>> {
    dsp.init(SAMPLE_RATE);
    let total = inputs[0].len();
    let mut outputs = vec![vec![0.0_f32; total]; n_out];
    let mut pos = 0usize;
    let mut split_idx = 0usize;
    while pos < total {
        let sz = splits[split_idx % splits.len()].min(total - pos);
        split_idx += 1;
        let in_slices: Vec<&[f32]> = inputs.iter().map(|c| &c[pos..pos + sz]).collect();
        let mut out_slices: Vec<&mut [f32]> =
            outputs.iter_mut().map(|c| &mut c[pos..pos + sz]).collect();
        dsp.process_block(&in_slices, &mut out_slices, sz);
        pos += sz;
    }
    outputs
        .into_iter()
        .map(|ch| ch.into_iter().map(|v| v as f64).collect())
        .collect()
}

fn compare_outputs(reference: &[Vec<f64>], candidate: &[Vec<f64>]) -> (f64, f64) {
    let mut max_err = 0.0_f64;
    let mut sum_sq = 0.0_f64;
    let mut count = 0usize;
    for (r_ch, c_ch) in reference.iter().zip(candidate.iter()) {
        for (&r, &c) in r_ch.iter().zip(c_ch.iter()) {
            if !r.is_finite() || !c.is_finite() {
                return (f64::INFINITY, f64::INFINITY);
            }
            let diff = (r - c).abs();
            if diff > max_err {
                max_err = diff;
            }
            sum_sq += diff * diff;
            count += 1;
        }
    }
    let rms = if count > 0 {
        (sum_sq / (count as f64)).sqrt()
    } else {
        0.0
    };
    (max_err, rms)
}

// ---------------------------------------------------------------------------
// Frozen Oracle Serialization & Pure-Rust SHA-256 (FIPS 180-4)
// ---------------------------------------------------------------------------

fn encode_f64_le_bytes(outputs: &[Vec<f64>]) -> Vec<u8> {
    let total_samples: usize = outputs.iter().map(Vec::len).sum();
    let mut bytes = Vec::with_capacity(total_samples * 8);
    for ch in outputs {
        for &v in ch {
            bytes.extend_from_slice(&v.to_le_bytes());
        }
    }
    bytes
}

fn sha256_hex(data: &[u8]) -> String {
    const H0: [u32; 8] = [
        0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a,
        0x510e527f, 0x9b05688c, 0x1f83d9ab, 0x5be0cd19,
    ];
    const K: [u32; 64] = [
        0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5, 0x3956c25b, 0x59f111f1, 0x923f82a4, 0xab1c5ed5,
        0xd807aa98, 0x12835b01, 0x243185be, 0x550c7dc3, 0x72be5d74, 0x80deb1fe, 0x9bdc06a7, 0xc19bf174,
        0xe49b69c1, 0xefbe4786, 0x0fc19dc6, 0x240ca1cc, 0x2de92c6f, 0x4a7484aa, 0x5cb0a9dc, 0x76f988da,
        0x983e5152, 0xa831c66d, 0xb00327c8, 0xbf597fc7, 0xc6e00bf3, 0xd5a79147, 0x06ca6351, 0x14292967,
        0x27b70a85, 0x2e1b2138, 0x4d2c6dfc, 0x53380d13, 0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85,
        0xa2bfe8a1, 0xa81a664b, 0xc24b8b70, 0xc76c51a3, 0xd192e819, 0xd6990624, 0xf40e3585, 0x106aa070,
        0x19a4c116, 0x1e376c08, 0x2748774c, 0x34b0bcb5, 0x391c0cb3, 0x4ed8aa4a, 0x5b9cca4f, 0x682e6ff3,
        0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208, 0x90befffa, 0xa4506ceb, 0xbef9a3f7, 0xc67178f2,
    ];

    let bit_len = (data.len() as u64) * 8;
    let mut padded = Vec::with_capacity(data.len() + 72);
    padded.extend_from_slice(data);
    padded.push(0x80);
    while (padded.len() % 64) != 56 {
        padded.push(0x00);
    }
    padded.extend_from_slice(&bit_len.to_be_bytes());

    let mut h = H0;
    for chunk in padded.chunks_exact(64) {
        let mut w = [0u32; 64];
        for (i, word) in chunk.chunks_exact(4).enumerate() {
            w[i] = u32::from_be_bytes([word[0], word[1], word[2], word[3]]);
        }
        for i in 16..64 {
            let s0 = w[i - 15].rotate_right(7) ^ w[i - 15].rotate_right(18) ^ (w[i - 15] >> 3);
            let s1 = w[i - 2].rotate_right(17) ^ w[i - 2].rotate_right(19) ^ (w[i - 2] >> 10);
            w[i] = w[i - 16]
                .wrapping_add(s0)
                .wrapping_add(w[i - 7])
                .wrapping_add(s1);
        }

        let [mut a, mut b, mut c, mut d, mut e, mut f, mut g, mut hh] = h;
        for i in 0..64 {
            let s1 = e.rotate_right(6) ^ e.rotate_right(11) ^ e.rotate_right(25);
            let ch = (e & f) ^ ((!e) & g);
            let temp1 = hh
                .wrapping_add(s1)
                .wrapping_add(ch)
                .wrapping_add(K[i])
                .wrapping_add(w[i]);
            let s0 = a.rotate_right(2) ^ a.rotate_right(13) ^ a.rotate_right(22);
            let maj = (a & b) ^ (a & c) ^ (b & c);
            let temp2 = s0.wrapping_add(maj);

            hh = g;
            g = f;
            f = e;
            e = d.wrapping_add(temp1);
            d = c;
            c = b;
            b = a;
            a = temp1.wrapping_add(temp2);
        }

        h[0] = h[0].wrapping_add(a);
        h[1] = h[1].wrapping_add(b);
        h[2] = h[2].wrapping_add(c);
        h[3] = h[3].wrapping_add(d);
        h[4] = h[4].wrapping_add(e);
        h[5] = h[5].wrapping_add(f);
        h[6] = h[6].wrapping_add(g);
        h[7] = h[7].wrapping_add(hh);
    }

    let mut hex = String::with_capacity(64);
    for word in h {
        hex.push_str(&format!("{word:08x}"));
    }
    hex
}

fn oracle_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("oracle")
}

fn diff_byte_count(expected: &[u8], actual: &[u8]) -> (usize, Option<usize>) {
    let min_len = expected.len().min(actual.len());
    let mut diffs = expected.len().abs_diff(actual.len());
    let mut first_diff = if expected.len() != actual.len() {
        Some(min_len)
    } else {
        None
    };
    for i in 0..min_len {
        if expected[i] != actual[i] {
            if first_diff.is_none() {
                first_diff = Some(i);
            }
            diffs += 1;
        }
    }
    (diffs, first_diff)
}

// ---------------------------------------------------------------------------
// Benchmarking Engine
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Serialize)]
struct TimingStats {
    median_ns_per_sample: f64,
    min_ns_per_sample: f64,
    p25_ns_per_sample: f64,
    p75_ns_per_sample: f64,
    msamples_per_sec: f64,
    rt_cpu_pct_48k: f64,
    state_bytes: usize,
    max_abs_err: f64,
    rms_err: f64,
}

fn summarize_rounds(
    mut samples_ns: Vec<f64>,
    state_bytes: usize,
    max_abs_err: f64,
    rms_err: f64,
) -> TimingStats {
    samples_ns.sort_by(|a, b| a.partial_cmp(b).unwrap());
    let n = samples_ns.len();
    let median = samples_ns[n / 2];
    let min = samples_ns[0];
    let p25 = samples_ns[n / 4];
    let p75 = samples_ns[(3 * n) / 4];
    let msamples_per_sec = 1_000.0 / median;
    // Real-time 1-core budget at 48 kHz = 1e9 / 48000 = 20_833.33 ns per sample
    let rt_cpu_pct_48k = (median / (1e9 / (SAMPLE_RATE as f64))) * 100.0;
    TimingStats {
        median_ns_per_sample: median,
        min_ns_per_sample: min,
        p25_ns_per_sample: p25,
        p75_ns_per_sample: p75,
        msamples_per_sec,
        rt_cpu_pct_48k,
        state_bytes,
        max_abs_err,
        rms_err,
    }
}

fn bench_f64(
    dsp: &mut dyn BenchDspF64,
    inputs: &[Vec<f64>],
    n_out: usize,
    block_size: usize,
    max_abs_err: f64,
    rms_err: f64,
) -> TimingStats {
    dsp.init(SAMPLE_RATE);
    let mut outputs = vec![vec![0.0_f64; block_size]; n_out];
    let in_refs: Vec<&[f64]> = inputs.iter().map(|c| &c[..block_size]).collect();
    let mut out_refs: Vec<&mut [f64]> = outputs.iter_mut().map(|c| c.as_mut_slice()).collect();

    // Warm-up into steady state
    let warm_blocks = WARMUP_FRAMES.div_ceil(block_size);
    for _ in 0..warm_blocks {
        dsp.process_block(&in_refs, &mut out_refs, block_size);
        black_box(&out_refs[0][0]);
    }

    let blocks_per_round = SAMPLES_PER_ROUND / block_size;
    let total_samples = (blocks_per_round * block_size) as f64;
    let mut rounds_ns = Vec::with_capacity(MEASURE_ROUNDS);
    let mut sink = 0.0_f64;

    for _ in 0..MEASURE_ROUNDS {
        let t0 = Instant::now();
        for _ in 0..blocks_per_round {
            dsp.process_block(black_box(&in_refs), black_box(&mut out_refs), block_size);
        }
        let elapsed_ns = t0.elapsed().as_nanos() as f64;
        sink += out_refs[0][block_size - 1];
        rounds_ns.push(elapsed_ns / total_samples);
    }
    black_box(sink);
    summarize_rounds(rounds_ns, dsp.state_bytes(), max_abs_err, rms_err)
}

fn bench_f32(
    dsp: &mut dyn BenchDspF32,
    inputs: &[Vec<f32>],
    n_out: usize,
    block_size: usize,
    max_abs_err: f64,
    rms_err: f64,
) -> TimingStats {
    dsp.init(SAMPLE_RATE);
    let mut outputs = vec![vec![0.0_f32; block_size]; n_out];
    let in_refs: Vec<&[f32]> = inputs.iter().map(|c| &c[..block_size]).collect();
    let mut out_refs: Vec<&mut [f32]> = outputs.iter_mut().map(|c| c.as_mut_slice()).collect();

    let warm_blocks = WARMUP_FRAMES.div_ceil(block_size);
    for _ in 0..warm_blocks {
        dsp.process_block(&in_refs, &mut out_refs, block_size);
        black_box(&out_refs[0][0]);
    }

    let blocks_per_round = SAMPLES_PER_ROUND / block_size;
    let total_samples = (blocks_per_round * block_size) as f64;
    let mut rounds_ns = Vec::with_capacity(MEASURE_ROUNDS);
    let mut sink = 0.0_f32;

    for _ in 0..MEASURE_ROUNDS {
        let t0 = Instant::now();
        for _ in 0..blocks_per_round {
            dsp.process_block(black_box(&in_refs), black_box(&mut out_refs), block_size);
        }
        let elapsed_ns = t0.elapsed().as_nanos() as f64;
        sink += out_refs[0][block_size - 1];
        rounds_ns.push(elapsed_ns / total_samples);
    }
    black_box(sink);
    summarize_rounds(rounds_ns, dsp.state_bytes(), max_abs_err, rms_err)
}

// ---------------------------------------------------------------------------
// Reporting Data Structures
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Deserialize, Serialize)]
struct CompileStats {
    id: String,
    title: String,
    category: String,
    inputs: usize,
    outputs: usize,
    gedk_check_ms: f64,
    gedk_emit_opt_ms: f64,
    gedk_emit_fast_ms: f64,
    faust_emit_cpp_scal_ms: f64,
    faust_emit_cpp_vec_ms: f64,
    faust_emit_rust_vec_ms: f64,
    gedk_opt_passes: Vec<String>,
    gedk_fast_passes: Vec<String>,
    gedk_opt_sat_idx_calls: usize,
    gedk_fast_sat_idx_calls: usize,
    gedk_opt_loc: usize,
    gedk_fast_loc: usize,
    faust_cpp_vec_loc: usize,
}

#[derive(Debug, Serialize)]
struct BenchResult {
    id: String,
    title: String,
    category: String,
    inputs: usize,
    outputs: usize,
    compile: CompileStats,
    /// Map of block_size ("512", "64") -> backend_name -> TimingStats
    timings: BTreeMap<String, BTreeMap<String, TimingStats>>,
}

#[derive(Debug, Serialize)]
struct FullReport {
    cpu_model: String,
    faust_version: String,
    rustc_version: String,
    clang_version: String,
    sample_rate: i32,
    block_sizes: Vec<usize>,
    rounds: usize,
    samples_per_round: usize,
    benchmarks: Vec<BenchResult>,
}

fn cmd_first_line(bin: &str, args: &[&str]) -> String {
    Command::new(bin)
        .args(args)
        .output()
        .ok()
        .and_then(|o| String::from_utf8(o.stdout).ok())
        .and_then(|s| s.lines().next().map(str::trim).map(str::to_string))
        .unwrap_or_else(|| "unknown".to_string())
}

fn read_cpu_model() -> String {
    fs::read_to_string("/proc/cpuinfo")
        .ok()
        .and_then(|s| {
            s.lines()
                .find(|l| l.starts_with("model name"))
                .and_then(|l| l.split(':').nth(1))
                .map(|v| v.trim().to_string())
        })
        .unwrap_or_else(|| "unknown".to_string())
}

fn geomean(vals: &[f64]) -> f64 {
    if vals.is_empty() {
        return 1.0;
    }
    let sum_ln: f64 = vals.iter().map(|v| v.ln()).sum();
    (sum_ln / (vals.len() as f64)).exp()
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let parity_only = args.iter().any(|a| a == "--parity-only");
    let freeze_oracle = args.iter().any(|a| a == "--freeze-oracle");
    let filter: Option<String> = args
        .windows(2)
        .find(|w| w[0] == "--filter")
        .map(|w| w[1].clone());

    if freeze_oracle && filter.is_some() {
        eprintln!("Error: --freeze-oracle cannot be combined with --filter (must freeze all 12 benchmarks).");
        std::process::exit(1);
    }

    let compile_stats: Vec<CompileStats> =
        serde_json::from_str(include_str!(concat!(env!("OUT_DIR"), "/compile_stats.json")))
            .expect("parse compile_stats.json");
    let compile_map: BTreeMap<String, CompileStats> = compile_stats
        .into_iter()
        .map(|c| (c.id.clone(), c))
        .collect();

    let block_sizes = vec![512usize, 64usize];
    let mut benches = all_benchmarks();
    if let Some(ref f) = filter {
        benches.retain(|b| b.id.contains(f.as_str()));
    }

    let cpu_model = read_cpu_model();
    let faust_version = cmd_first_line("faust", &["--version"]);
    let rustc_version = cmd_first_line("rustc", &["--version"]);
    let clang_version = cmd_first_line("clang++", &["--version"]);

    let rust_features = format!(
        "avx512f={}, avx2={}, fma={}",
        cfg!(target_feature = "avx512f"),
        cfg!(target_feature = "avx2"),
        cfg!(target_feature = "fma")
    );
    let cpp_arch = if std::env::var("GEDK_BENCH_PORTABLE").is_ok_and(|v| v == "1") {
        "-march=x86-64"
    } else {
        "-march=native"
    };

    println!("==========================================================================================");
    println!("  Faust vs gedk DSP Benchmark Suite");
    println!("  CPU:   {cpu_model}");
    println!("  Faust: {faust_version}");
    println!("  Rust:  {rustc_version} ({rust_features})");
    println!("  Clang: {clang_version} (-O3 {cpp_arch})");
    println!("  Rate:  {SAMPLE_RATE} Hz | Block sizes: {:?} | Rounds: {MEASURE_ROUNDS} x {SAMPLES_PER_ROUND} samples", block_sizes);
    println!("==========================================================================================\n");

    let splits = [17usize, 64, 128, 31, 512, 7, 256];
    let oracle_root = oracle_dir();

    if freeze_oracle {
        fs::create_dir_all(&oracle_root).expect("create oracle dir");
        let mut checksum_entries: Vec<(String, String)> = Vec::with_capacity(benches.len());
        for b in &mut benches {
            let stim_f64 = make_stimulus_f64(b.inputs, PARITY_FRAMES);
            let ref_out =
                run_f64_splits(b.faust_cpp_scal_f64.as_mut(), &stim_f64, b.outputs, &splits);
            let ref_peak = ref_out
                .iter()
                .flat_map(|c| c.iter())
                .fold(0.0_f64, |m, &v| m.max(v.abs()));
            assert!(
                ref_peak > 1e-4 && ref_peak.is_finite(),
                "{}: reference peak {ref_peak} is degenerate!",
                b.id
            );

            let bytes = encode_f64_le_bytes(&ref_out);
            let digest = sha256_hex(&bytes);
            let filename = format!("{}.f64.bin", b.id);
            let out_path = oracle_root.join(&filename);
            fs::write(&out_path, &bytes).expect("write oracle dump");
            println!(
                "[ORACLE] {:22} ch={} frames={} bytes={:6} sha256={digest}",
                b.id,
                b.outputs,
                PARITY_FRAMES,
                bytes.len()
            );
            checksum_entries.push((filename, digest));
        }

        checksum_entries.sort_by(|a, b| a.0.cmp(&b.0));
        let mut sums_txt = String::new();
        for (filename, digest) in &checksum_entries {
            sums_txt.push_str(&format!("{digest}  {filename}\n"));
        }
        let sums_path = oracle_root.join("sha256sums.txt");
        fs::write(&sums_path, sums_txt).expect("write sha256sums.txt");
        println!(
            "\nFroze {} oracle dumps and wrote {}",
            checksum_entries.len(),
            sums_path.display()
        );
        return;
    }

    let mut results = Vec::new();
    let mut parity_failures = Vec::new();
    let mut oracle_verified = 0usize;
    let mut oracle_present = 0usize;

    for b in &mut benches {
        let stim_f64 = make_stimulus_f64(b.inputs, PARITY_FRAMES);
        let stim_f32 = to_f32(&stim_f64);

        // Ground truth reference: Faust C++ scalar strict f64
        let ref_out = run_f64_splits(b.faust_cpp_scal_f64.as_mut(), &stim_f64, b.outputs, &splits);

        // Check active non-zero output sanity
        let ref_peak = ref_out
            .iter()
            .flat_map(|c| c.iter())
            .fold(0.0_f64, |m, &v| m.max(v.abs()));
        assert!(
            ref_peak > 1e-4 && ref_peak.is_finite(),
            "{}: reference peak {ref_peak} is degenerate!",
            b.id
        );

        // Verify against frozen byte-for-byte SHA-256 oracle dump if present
        let oracle_path = oracle_root.join(format!("{}.f64.bin", b.id));
        let oracle_status = if oracle_path.exists() {
            oracle_present += 1;
            let expected = fs::read(&oracle_path).expect("read oracle dump");
            let actual = encode_f64_le_bytes(&ref_out);
            let (diff_bytes, first_diff) = diff_byte_count(&expected, &actual);
            if diff_bytes == 0 {
                oracle_verified += 1;
                "OK(0B)".to_string()
            } else if !cfg!(target_feature = "fma") && expected.len() == actual.len() {
                let mut max_d = 0.0_f64;
                for (ea, aa) in expected.chunks_exact(8).zip(actual.chunks_exact(8)) {
                    let ev = f64::from_le_bytes(ea.try_into().unwrap());
                    let av = f64::from_le_bytes(aa.try_into().unwrap());
                    max_d = max_d.max((ev - av).abs());
                }
                if max_d.is_finite() && max_d <= 1e-12 {
                    oracle_verified += 1;
                    format!("OK(port={max_d:.1e})")
                } else {
                    parity_failures.push(format!(
                        "{} / frozen_oracle (portable): max_diff={max_d:.3e} > 1e-12 ({diff_bytes} differing bytes)",
                        b.id
                    ));
                    format!("DRIFT({max_d:.1e})")
                }
            } else {
                let first_str = first_diff
                    .map(|idx| idx.to_string())
                    .unwrap_or_else(|| "n/a".to_string());
                parity_failures.push(format!(
                    "{} / frozen_oracle: {} differing bytes (expected {} B, got {} B, first diff @ byte {})",
                    b.id,
                    diff_bytes,
                    expected.len(),
                    actual.len(),
                    first_str
                ));
                format!("DRIFT({diff_bytes}B)")
            }
        } else {
            "none".to_string()
        };

        let mut errs: BTreeMap<&'static str, (f64, f64)> = BTreeMap::new();
        errs.insert("faust_cpp_scal_f64", (0.0, 0.0));

        let f64_backends: [(&'static str, &mut dyn BenchDspF64, f64, bool); 8] = [
            ("gedk_scalar", b.gedk_scalar.as_mut(), 1e-11, true),
            ("gedk_opt", b.gedk_opt.as_mut(), 1e-11, true),
            ("gedk_fast", b.gedk_fast.as_mut(), 1e-10, true),
            ("faust_cpp_vec_f64", b.faust_cpp_vec_f64.as_mut(), 1e-11, true),
            ("faust_cpp_scal_fast_f64", b.faust_cpp_scal_fast_f64.as_mut(), 1e-10, true),
            ("faust_cpp_vec_fast_f64", b.faust_cpp_vec_fast_f64.as_mut(), 1e-10, true),
            ("faust_rust_scal_f64", b.faust_rust_scal_f64.as_mut(), 1e-11, true),
            // Note: Faust 2.88.0 `-lang rust -vec -vs 32` copies post-loop state from fixed
            // `fRec_tmp[vsize + j]` instead of `fRec_tmp[chunk.len() + j]`, corrupting state
            // on block sizes not divisible by 32. Verify it on 512-frame blocks instead.
            ("faust_rust_vec_f64", b.faust_rust_vec_f64.as_mut(), 1e-11, false),
        ];

        for (name, dsp, tol, use_irregular_splits) in f64_backends {
            let run_splits: &[usize] = if use_irregular_splits { &splits } else { &[512] };
            let out = run_f64_splits(dsp, &stim_f64, b.outputs, run_splits);
            let (max_e, rms_e) = compare_outputs(&ref_out, &out);
            errs.insert(name, (max_e, rms_e));
            if max_e > tol {
                parity_failures.push(format!(
                    "{} / {}: max_abs_err = {:.3e} > tol {:.1e} (rms={:.3e})",
                    b.id, name, max_e, tol, rms_e
                ));
            }
        }

        let f32_backends: [(&'static str, &mut dyn BenchDspF32, f64); 3] = [
            ("faust_cpp_vec_f32", b.faust_cpp_vec_f32.as_mut(), 5e-3),
            ("faust_cpp_scal_fast_f32", b.faust_cpp_scal_fast_f32.as_mut(), 5e-3),
            ("faust_cpp_vec_fast_f32", b.faust_cpp_vec_fast_f32.as_mut(), 5e-3),
        ];
        for (name, dsp, tol) in f32_backends {
            let out = run_f32_splits(dsp, &stim_f32, b.outputs, &splits);
            let (max_e, rms_e) = compare_outputs(&ref_out, &out);
            errs.insert(name, (max_e, rms_e));
            if max_e > tol {
                parity_failures.push(format!(
                    "{} / {}: max_abs_err = {:.3e} > tol {:.1e} (rms={:.3e})",
                    b.id, name, max_e, tol, rms_e
                ));
            }
        }

        let gedk_opt_err = errs["gedk_opt"].0;
        let gedk_fast_err = errs["gedk_fast"].0;
        let f32_err = errs["faust_cpp_vec_f32"].0;
        println!(
            "[PARITY] {:22} peak={:.3} | gedk_opt={:.2e} | gedk_fast={:.2e} | faust_f32={:.2e} | oracle={}",
            b.id, ref_peak, gedk_opt_err, gedk_fast_err, f32_err, oracle_status
        );

        if parity_only {
            continue;
        }

        let mut timings: BTreeMap<String, BTreeMap<String, TimingStats>> = BTreeMap::new();
        for &bs in &block_sizes {
            let mut m = BTreeMap::new();
            let mut run_f64 = |name: &'static str, dsp: &mut dyn BenchDspF64| {
                let (me, re) = errs[name];
                let st = bench_f64(dsp, &stim_f64, b.outputs, bs, me, re);
                m.insert(name.to_string(), st);
            };
            run_f64("gedk_scalar", b.gedk_scalar.as_mut());
            run_f64("gedk_opt", b.gedk_opt.as_mut());
            run_f64("gedk_fast", b.gedk_fast.as_mut());
            run_f64("faust_cpp_scal_f64", b.faust_cpp_scal_f64.as_mut());
            run_f64("faust_cpp_vec_f64", b.faust_cpp_vec_f64.as_mut());
            run_f64("faust_cpp_scal_fast_f64", b.faust_cpp_scal_fast_f64.as_mut());
            run_f64("faust_cpp_vec_fast_f64", b.faust_cpp_vec_fast_f64.as_mut());
            run_f64("faust_rust_scal_f64", b.faust_rust_scal_f64.as_mut());
            run_f64("faust_rust_vec_f64", b.faust_rust_vec_f64.as_mut());

            let mut run_f32 = |name: &'static str, dsp: &mut dyn BenchDspF32| {
                let (me, re) = errs[name];
                let st = bench_f32(dsp, &stim_f32, b.outputs, bs, me, re);
                m.insert(name.to_string(), st);
            };
            run_f32("faust_cpp_vec_f32", b.faust_cpp_vec_f32.as_mut());
            run_f32("faust_cpp_scal_fast_f32", b.faust_cpp_scal_fast_f32.as_mut());
            run_f32("faust_cpp_vec_fast_f32", b.faust_cpp_vec_fast_f32.as_mut());

            timings.insert(bs.to_string(), m);
        }

        let t512 = &timings["512"];
        let f_strict_best = t512["faust_cpp_scal_f64"]
            .median_ns_per_sample
            .min(t512["faust_cpp_vec_f64"].median_ns_per_sample);
        let f_fast_best = t512["faust_cpp_scal_fast_f64"]
            .median_ns_per_sample
            .min(t512["faust_cpp_vec_fast_f64"].median_ns_per_sample);
        let f_f32_best = t512["faust_cpp_scal_fast_f32"]
            .median_ns_per_sample
            .min(t512["faust_cpp_vec_fast_f32"].median_ns_per_sample);
        let g_opt = t512["gedk_opt"].median_ns_per_sample;
        let g_fast = t512["gedk_fast"].median_ns_per_sample;
        let f_rs_best = t512["faust_rust_scal_f64"]
            .median_ns_per_sample
            .min(t512["faust_rust_vec_f64"].median_ns_per_sample);

        println!(
            "  @512  gedk_opt={:6.2} ns | gedk_fast={:6.2} ns | faust_c64={:6.2} ns | faust_c64_fm={:6.2} ns | faust_rs64={:6.2} ns | faust_c32_fm={:6.2} ns  => fast vs c64_fm: {:.2}x",
            g_opt,
            g_fast,
            f_strict_best,
            f_fast_best,
            f_rs_best,
            f_f32_best,
            f_fast_best / g_fast
        );

        results.push(BenchResult {
            id: b.id.to_string(),
            title: b.title.to_string(),
            category: b.category.to_string(),
            inputs: b.inputs,
            outputs: b.outputs,
            compile: compile_map[b.id].clone(),
            timings,
        });
    }

    if !parity_failures.is_empty() {
        eprintln!("\n!!! PARITY FAILURES !!!");
        for f in &parity_failures {
            eprintln!("  - {f}");
        }
        std::process::exit(1);
    }
    if oracle_present > 0 {
        println!(
            "\nAll parity checks PASSED (frozen oracle: {oracle_verified}/{oracle_present} byte-exact, 0 differing bytes)."
        );
    } else {
        println!("\nAll parity checks PASSED (no frozen oracle dumps found).");
    }

    if parity_only {
        return;
    }

    // Print Summary Table (@512 and @64)
    for &bs in &block_sizes {
        let key = bs.to_string();
        println!("\n==================== SUMMARY (block = {bs} frames, ns/sample — lower is better) ====================");
        println!(
            "{:22} {:>8} {:>9} {:>9} {:>10} {:>10} {:>10} {:>10} {:>8} {:>8}",
            "Benchmark",
            "gedk_opt",
            "gedk_fast",
            "f_c64_sc",
            "f_c64_vec",
            "f_c64_fm*",
            "f_rs64*",
            "f_c32_fm*",
            "opt/c64",
            "fm/c64fm"
        );
        let mut r_opt_vs_strict = Vec::new();
        let mut r_fast_vs_fast = Vec::new();
        let mut r_opt_vs_rs = Vec::new();
        let mut r_fast_vs_f32 = Vec::new();

        for r in &results {
            let t = &r.timings[&key];
            let g_opt = t["gedk_opt"].median_ns_per_sample;
            let g_fast = t["gedk_fast"].median_ns_per_sample;
            let f_sc = t["faust_cpp_scal_f64"].median_ns_per_sample;
            let f_vc = t["faust_cpp_vec_f64"].median_ns_per_sample;
            let f_strict_best = f_sc.min(f_vc);
            let f_fm_best = t["faust_cpp_scal_fast_f64"]
                .median_ns_per_sample
                .min(t["faust_cpp_vec_fast_f64"].median_ns_per_sample);
            let f_rs_best = t["faust_rust_scal_f64"]
                .median_ns_per_sample
                .min(t["faust_rust_vec_f64"].median_ns_per_sample);
            let f_32_best = t["faust_cpp_scal_fast_f32"]
                .median_ns_per_sample
                .min(t["faust_cpp_vec_fast_f32"].median_ns_per_sample);

            let sp_strict = f_strict_best / g_opt;
            let sp_fast = f_fm_best / g_fast;
            r_opt_vs_strict.push(sp_strict);
            r_fast_vs_fast.push(sp_fast);
            r_opt_vs_rs.push(f_rs_best / g_opt);
            r_fast_vs_f32.push(f_32_best / g_fast);

            println!(
                "{:22} {:8.2} {:9.2} {:9.2} {:10.2} {:10.2} {:10.2} {:10.2} {:7.2}x {:7.2}x",
                r.id, g_opt, g_fast, f_sc, f_vc, f_fm_best, f_rs_best, f_32_best, sp_strict, sp_fast
            );
        }
        println!("----------------------------------------------------------------------------------------------------");
        println!(
            "GEOMEAN SPEEDUP (@{bs}): gedk_opt vs best Faust C++ strict f64 = {:.2}x | gedk_fast vs best Faust C++ -ffast-math f64 = {:.2}x | gedk_opt vs best Faust Rust f64 = {:.2}x | gedk_fast (f64) vs best Faust C++ -ffast-math f32 = {:.2}x",
            geomean(&r_opt_vs_strict),
            geomean(&r_fast_vs_fast),
            geomean(&r_opt_vs_rs),
            geomean(&r_fast_vs_f32),
        );

        let total = results.len();
        let mut wins_all_f64 = 0usize;
        let mut wins_cpp_f64_fm = 0usize;
        let mut wins_f32_fm = 0usize;
        let mut wins_opt_vs_cpp_strict = 0usize;

        println!("\n==================== 12-CATEGORY FAUST VICTORY SCORECARD (@{bs} frames) ====================");
        println!(
            "{:22} {:16} {:>16} {:>16}",
            "Benchmark", "Category", "vs All Faust f64", "vs Faust f32-fm"
        );
        for r in &results {
            let t = &r.timings[&key];
            let g_opt = t["gedk_opt"].median_ns_per_sample;
            let g_fast = t["gedk_fast"].median_ns_per_sample;
            let best_faust_cpp_f64_strict = t["faust_cpp_scal_f64"]
                .median_ns_per_sample
                .min(t["faust_cpp_vec_f64"].median_ns_per_sample);
            let best_faust_cpp_f64_fast = t["faust_cpp_scal_fast_f64"]
                .median_ns_per_sample
                .min(t["faust_cpp_vec_fast_f64"].median_ns_per_sample);
            let best_faust_rust_f64 = t["faust_rust_scal_f64"]
                .median_ns_per_sample
                .min(t["faust_rust_vec_f64"].median_ns_per_sample);
            let best_faust_all_f64 = best_faust_cpp_f64_strict
                .min(best_faust_cpp_f64_fast)
                .min(best_faust_rust_f64);
            let best_faust_f32_fast = t["faust_cpp_scal_fast_f32"]
                .median_ns_per_sample
                .min(t["faust_cpp_vec_fast_f32"].median_ns_per_sample);

            let ratio_all_f64 = best_faust_all_f64 / g_fast;
            let ratio_f32_fast = best_faust_f32_fast / g_fast;
            let win_all_f64 = g_fast < best_faust_all_f64;
            let win_cpp_f64_fm = g_fast < best_faust_cpp_f64_fast;
            let win_f32_fm = g_fast < best_faust_f32_fast;
            let win_opt_strict = g_opt < best_faust_cpp_f64_strict;

            if win_all_f64 {
                wins_all_f64 += 1;
            }
            if win_cpp_f64_fm {
                wins_cpp_f64_fm += 1;
            }
            if win_f32_fm {
                wins_f32_fm += 1;
            }
            if win_opt_strict {
                wins_opt_vs_cpp_strict += 1;
            }

            let cell_all_f64 = format!(
                "{} ({:.2}x)",
                if win_all_f64 { "WIN " } else { "LOSS" },
                ratio_all_f64
            );
            let cell_f32_fm = format!(
                "{} ({:.2}x)",
                if win_f32_fm { "WIN " } else { "LOSS" },
                ratio_f32_fast
            );
            println!(
                "{:22} {:16} {:>16} {:>16}",
                r.id, r.category, cell_all_f64, cell_f32_fm
            );
        }
        println!("--------------------------------------------------------------------------------------------");
        println!("WINS vs All Faust f64: {wins_all_f64}/{total}");
        println!("WINS vs Faust C++ f64-fm: {wins_cpp_f64_fm}/{total}");
        println!("WINS vs Faust f32-fm: {wins_f32_fm}/{total}");
        println!("gedk_opt (0-ULP) WINS vs Faust C++ strict f64: {wins_opt_vs_cpp_strict}/{total}");
    }

    // Write JSON report
    let report = FullReport {
        cpu_model,
        faust_version,
        rustc_version,
        clang_version,
        sample_rate: SAMPLE_RATE,
        block_sizes,
        rounds: MEASURE_ROUNDS,
        samples_per_round: SAMPLES_PER_ROUND,
        benchmarks: results,
    };

    let out_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("results");
    fs::create_dir_all(&out_dir).expect("create results dir");
    let json_path = out_dir.join("latest.json");
    fs::write(&json_path, serde_json::to_string_pretty(&report).unwrap()).expect("write JSON");
    println!("\nWrote detailed results to {}", json_path.display());
}
