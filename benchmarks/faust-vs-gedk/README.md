# Faust vs gedk DSP Benchmark Suite

A reproducible, parity-verified head-to-head benchmark suite comparing the `gedk` functional DSP compiler (`gedk-fx-compiler`) against **Faust** across 12 representative audio DSP workloads and 12 backend configurations.

## Workloads (12 Paired `.gedk` and `.dsp` Implementations)

| # | ID | Category | I/O | What it stresses |
|---|---|---|---:|---|
| 01 | `01_waveshaper_tanh` | Stateless SIMD | 2→2 | Pure data-parallel `exp`-based hyperbolic tangent waveshaper + mix |
| 02 | `02_one_pole_smooth` | 1-Pole IIR | 2→2 | Loop-carried 1-pole IIR latency (`Lookahead-4` Hillis-Steele vs Faust) |
| 03 | `03_biquad_eq4` | Cascaded Biquad | 2→2 | 4-band cascaded RBJ parametric EQ (`Lookahead-4` Block-State-Space AVX-512) |
| 04 | `04_quad_svf` | Parallel ZDF SVF | 4→4 | 4-channel parallel Cytomic trapezoidal ZDF SVF (`SoA-Lanes`) |
| 05 | `05_svf_lfo_mod` | Time-Varying IIR | 2→2 | Audio-rate quadrature LFO-modulated ZDF SVF (per-sample `sin`/`cos`/`tan`/div) |
| 06 | `06_lfo_chorus_delay` | Modulated Delay | 2→2 | Fractional linear-interpolated modulated feedback chorus/delay |
| 07 | `07_fdn_reverb` | Delay Network | 2→2 | 4×4 Hadamard FDN reverb with 1-pole HF damping & prime delay taps |
| 08 | `08_compressor_ff` | Dynamics / Nonlinear | 2→2 | Stereo feed-forward peak compressor (branchy feedback + `log10`/`pow`) |
| 09 | `09_poly8_synth` | Poly Synth + Trig | 2→2 | 8-voice sine oscillator + 1-pole LP + cubic softclipper bank |
| 10 | `10_polyblep_ladder` | Nonlinear Synth | 2→2 | 4-voice PolyBLEP sawtooth + nonlinear 4-pole Padé-`tanh` ladder filter |
| 11 | `11_modal_bank16` | Wide Filter Bank | 2→2 | 16-mode parallel ZDF bandpass modal resonator bank (32 states) |
| 12 | `12_karplus_strong` | Physical Modeling | 2→2 | Stereo fractional-delay Karplus-Strong waveguide string + 2-tap LP |

## Backends Tested (12 per Workload = 144 Instances)

- **gedk (`f64`)**: `gedk_scalar` (`NormalizedScalar`), `gedk_opt` (`Optimized`, 0-ULP default), `gedk_fast` (`FastMath`, opt-in `<= 1e-12`)
- **Faust C++ strict (`f64`, `-fno-math-errno`)**: `faust_cpp_scal_f64`, `faust_cpp_vec_f64` (`-vec -vs 32`)
- **Faust C++ fast (`f64`, `-ffast-math`)**: `faust_cpp_scal_fast_f64`, `faust_cpp_vec_fast_f64`
- **Faust Rust (`f64`, same `rustc`)**: `faust_rust_scal_f64`, `faust_rust_vec_f64` (`-vec -vs 32`)
- **Faust C++ default single precision (`f32`)**: `faust_cpp_vec_f32` (strict), `faust_cpp_scal_fast_f32`, `faust_cpp_vec_fast_f32` (`-ffast-math`)

## Running

Prerequisites: `faust`, `clang++`, `rustc`/`cargo`.

```bash
cd benchmarks/faust-vs-gedk

# 1. Verify sample-by-sample numerical parity only (fast):
cargo run --release -- --parity-only

# 2. Run the full native-tuned suite (-march=native / -C target-cpu=native):
cargo run --release

# 3. Filter to a subset of benchmarks:
cargo run --release -- --filter biquad

# 4. Run a symmetric portable x86-64 baseline build (simulating distributed plugins):
GEDK_BENCH_PORTABLE=1 CARGO_TARGET_DIR=target-portable \
  RUSTFLAGS="-C target-cpu=x86-64" \
  cargo run --release
```

Results are written to `results/latest.json` (and saved reports live in `results/REPORT.md`, `results/native.json`, and `results/portable.json`).
