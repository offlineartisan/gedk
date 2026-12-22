# Faust vs gedk Performance Report

- **CPU**: `AMD Ryzen 9 7900X3D 12-Core Processor` (Zen 4, AVX-512F/VL + AVX2 + FMA, pinned **CPU-2** for both sweeps)
- **Faust**: `FAUST Version 2.88.0`
- **Rust**: `rustc 1.100.1 (20ddd0171 2026-11-25)`
- **Clang**: `clang version 23.1.5`
- **Audio setup**: `48000 Hz`, block sizes `[512, 64]`, active broadband + multi-sine stimulus, 1.0 s warm-up, `15` rounds × `196608` samples (~2.95M samples/backend)
- **Verification**:
  - `cargo test -p gedk-fx-compiler --release`: **45/45 PASSED**, 0 warnings (pure Rust, zero Rattle dependency)
  - `bazel test //gedk_faust_opt/... //dsp_core/... --nocache_test_results`: **4/4 PASSED**, 0 axioms, 0 duplicates (`dup_scan.py --min 2`), 3 planted-bug rejections verified (`tan_poly_f64x4` FMA swap, weakened RAW `3 <= d`, weakened WAR `d <= 509`)
  - Frozen SHA-256 oracles (`benchmarks/faust-vs-gedk/oracle/sha256sums.txt`): **12/12 `OK`**
  - Native `--parity-only`: **12/12 byte-exact (`0B` drift)**; max abs error vs Faust strict `f64` oracle: `gedk_opt <= 1.19e-13`, `gedk_fast <= 9.97e-14`
  - Portable: **12/12 within `<= 3.9e-14` vs native FMA oracle**; max abs error vs Faust strict `f64` oracle: `gedk_opt <= 1.29e-13`, `gedk_fast <= 1.04e-13` (vs Faust `f32 <= 3.15e-04`)

## Executive Summary (Geometric Mean Speedup & Scorecard Across All 12 Workloads)

| Comparison | Native `@512` (AVX-512+FMA) | Native `@64` (Low Latency) | Portable `@512` (`x86-64`) | Portable `@64` (`x86-64`) |
|---|---:|---:|---:|---:|
| **`gedk_fast` (`f64`)** vs **All Faust `f64`** | **2.24× (12/12)** | **2.03× (12/12)** | **2.54× (12/12)** | **2.39× (12/12)** |
| **`gedk_fast` (`f64`)** vs **Faust C++ `f64-fm`** | **2.60× (12/12)** | **2.40× (12/12)** | **3.13× (12/12)** | **2.95× (12/12)** |
| **`gedk_fast` (`f64`)** vs **Faust Rust `f64`** | **2.49× (12/12)** | **2.25× (12/12)** | **2.61× (12/12)** | **2.44× (12/12)** |
| **`gedk_fast` (`f64`)** vs **Faust C++ `f32-fm`** | **2.09× (12/12)** | **1.94× (12/12)** | **2.51× (12/12)** | **2.34× (12/12)** |
| **`gedk_opt` (0-ULP `f64`)** vs Faust C++ strict `f64` | **1.24× (8/12)** | **1.23× (8/12)** | **1.35× (8/12)** | **1.33× (8/12)** |
| **`gedk_opt` (0-ULP `f64`)** vs Faust Rust `f64` | **1.15× (7/12)** | **1.12× (9/12)** | **1.12× (7/12)** | **1.09× (6/12)** |

> **Result**: `gedk_fast` achieves a **12/12 clean sweep** against **All Faust `f64`**, **Faust C++ `f64-fm`**, and **Faust C++ `f32-fm`** on **both** Native and Portable builds, at **both** `@512` and `@64` frames.

## 1. Before vs After Optimization (`@512` frames, `gedk_fast` median ns/sample)

- **Native geomean self-speedup**: **1.50×** (`gedk_fast` vs Faust C++ `f64-fm`: `1.77×` → **`2.60×`**; vs `f32-fm`: `1.45×` → **`2.09×`**; `gedk_opt` vs strict `f64`: `1.11×` → **`1.24×`**)
- **Portable `x86-64` geomean self-speedup**: **8.74×** (`gedk_fast` vs Faust C++ `f64-fm`: `0.45×` → **`3.13×`**; vs `f32-fm`: `0.34×` → **`2.51×`**; `gedk_opt` vs strict `f64`: `1.24×` → **`1.35×`**)

| Benchmark | Native Before | Native After | Native Gain | Portable Before | Portable After | Portable Gain |
|---|---:|---:|---:|---:|---:|---:|
| `01_waveshaper_tanh` | 7.53 | **2.28** | **3.30×** | 10.70 | **2.24** | **4.77×** |
| `02_one_pole_smooth` | 0.70 | **0.66** | **1.06×** | 7.67 | **0.66** | **11.58×** |
| `03_biquad_eq4` | 4.15 | **4.03** | **1.03×** | 4.70 | **4.43** | **1.06×** |
| `04_quad_svf` | 3.46 | **3.14** | **1.10×** | 39.97 | **3.29** | **12.13×** |
| `05_svf_lfo_mod` | 30.37 | **9.99** | **3.04×** | 86.86 | **10.31** | **8.43×** |
| `06_lfo_chorus_delay` | 7.13 | **6.95** | **1.03×** | 86.23 | **6.97** | **12.36×** |
| `07_fdn_reverb` | 3.02 | **2.50** | **1.21×** | 18.96 | **2.01** | **9.43×** |
| `08_compressor_ff` | 15.26 | **4.68** | **3.26×** | 23.50 | **4.64** | **5.06×** |
| `09_poly8_synth` | 9.21 | **9.22** | **1.00×** | 271.84 | **9.24** | **29.42×** |
| `10_polyblep_ladder` | 32.16 | **31.31** | **1.03×** | 153.06 | **31.68** | **4.83×** |
| `11_modal_bank16` | 6.45 | **6.82** | **0.95×** | 186.84 | **7.80** | **23.95×** |
| `12_karplus_strong` | 2.82 | **1.06** | **2.65×** | 19.06 | **1.15** | **16.53×** |

## 2. Native Hardware-Tuned Results (`-march=native` / `-C target-cpu=native`, `512` frames)

All times are median **ns/sample** (lower is better). Faust `*` columns take the faster of scalar and `-vec -vs 32` builds so Faust is never penalized when `-vec` hurts.

| Benchmark | Category | `gedk_scal` | `gedk_opt` | `gedk_fast` | C++ `f64` (sc / vec) | C++ `f64-fm`* | Rust `f64`* | C++ `f32-fm`* | `opt` / C++ `f64` | `fast` / `f64-fm` | `fast` / All `f64` | `fast` / `f32-fm` |
|---|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|
| `01_waveshaper_tanh` | Stateless SIMD | 7.60 | **8.18** | **2.28** | 7.71 / 8.58 | 8.31 | 8.05 | 4.35 | 0.94× | **3.64×** | **3.38×** | **1.90×** |
| `02_one_pole_smooth` | 1-Pole IIR | 3.72 | **1.89** | **0.66** | 5.11 / 2.87 | 2.81 | 1.76 | 2.79 | 1.52× | **4.25×** | **2.66×** | **4.22×** |
| `03_biquad_eq4` | Cascaded Biquad | 9.81 | **10.61** | **4.03** | 7.59 / 18.42 | 7.58 | 8.18 | 7.30 | 0.72× | **1.88×** | **1.88×** | **1.81×** |
| `04_quad_svf` | Parallel ZDF SVF | 16.20 | **4.58** | **3.14** | 6.76 / 10.21 | 6.75 | 4.42 | 7.28 | 1.48× | **2.15×** | **1.41×** | **2.32×** |
| `05_svf_lfo_mod` | Time-Varying IIR | 32.24 | **32.75** | **9.99** | 25.25 / 32.82 | 25.28 | 25.43 | 23.43 | 0.77× | **2.53×** | **2.53×** | **2.35×** |
| `06_lfo_chorus_delay` | Modulated Delay | 17.78 | **13.82** | **6.95** | 13.40 / 13.06 | 13.06 | 14.23 | 8.52 | 0.95× | **1.88×** | **1.88×** | **1.23×** |
| `07_fdn_reverb` | Delay Network | 7.76 | **2.86** | **2.50** | 5.54 / 3.99 | 3.81 | 2.91 | 3.47 | 1.40× | **1.52×** | **1.16×** | **1.39×** |
| `08_compressor_ff` | Dynamics / Nonlinear | 19.76 | **15.79** | **4.68** | 15.99 / 16.08 | 11.28 | 16.07 | 6.85 | 1.01× | **2.41×** | **2.41×** | **1.46×** |
| `09_poly8_synth` | Poly Synth + Trig | 62.03 | **58.87** | **9.22** | 64.46 / 66.67 | 64.47 | 71.53 | 31.77 | 1.09× | **6.99×** | **6.99×** | **3.45×** |
| `10_polyblep_ladder` | Nonlinear Synth | 47.24 | **33.68** | **31.31** | 53.59 / 124.04 | 53.59 | 61.41 | 49.74 | 1.59× | **1.71×** | **1.71×** | **1.59×** |
| `11_modal_bank16` | Wide Filter Bank | 19.15 | **9.83** | **6.82** | 16.99 / 46.28 | 16.48 | 26.02 | 15.94 | 1.73× | **2.42×** | **2.42×** | **2.34×** |
| `12_karplus_strong` | Physical Modeling | 12.70 | **1.17** | **1.06** | 3.24 / 3.51 | 3.26 | 1.85 | 2.93 | 2.76× | **3.07×** | **1.74×** | **2.76×** |

## 3. Native Low-Latency Block Size (`64` frames = 1.33 ms @ 48 kHz)

| Benchmark | `gedk_opt` | `gedk_fast` | C++ `f64`* | C++ `f64-fm`* | Rust `f64`* | C++ `f32-fm`* | `fast` / `f64-fm` | `fast` / All `f64` | `fast` / `f32-fm` |
|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|
| `01_waveshaper_tanh` | 7.29 | **2.50** | 7.29 | 7.35 | 7.37 | 4.47 | **2.95×** | **2.92×** | **1.79×** |
| `02_one_pole_smooth` | 1.94 | **0.85** | 3.00 | 2.96 | 1.78 | 2.92 | **3.49×** | **2.11×** | **3.45×** |
| `03_biquad_eq4` | 11.97 | **5.45** | 8.36 | 8.26 | 8.93 | 7.76 | **1.51×** | **1.51×** | **1.42×** |
| `04_quad_svf` | 4.67 | **3.30** | 7.18 | 7.11 | 4.80 | 7.63 | **2.16×** | **1.45×** | **2.31×** |
| `05_svf_lfo_mod` | 33.10 | **10.39** | 25.42 | 25.45 | 25.56 | 23.63 | **2.45×** | **2.45×** | **2.27×** |
| `06_lfo_chorus_delay` | 14.21 | **7.28** | 13.10 | 13.14 | 14.62 | 8.67 | **1.80×** | **1.80×** | **1.19×** |
| `07_fdn_reverb` | 2.63 | **2.31** | 3.80 | 3.83 | 2.99 | 3.68 | **1.66×** | **1.30×** | **1.60×** |
| `08_compressor_ff` | 15.86 | **4.87** | 16.35 | 11.51 | 16.40 | 6.87 | **2.36×** | **2.36×** | **1.41×** |
| `09_poly8_synth` | 59.35 | **9.57** | 65.28 | 65.21 | 72.23 | 32.02 | **6.81×** | **6.81×** | **3.35×** |
| `10_polyblep_ladder` | 36.39 | **34.02** | 53.88 | 55.63 | 61.44 | 51.60 | **1.64×** | **1.58×** | **1.52×** |
| `11_modal_bank16` | 10.80 | **8.15** | 18.29 | 17.97 | 27.47 | 16.47 | **2.20×** | **2.20×** | **2.02×** |
| `12_karplus_strong` | 1.40 | **1.35** | 3.49 | 3.52 | 1.52 | 3.04 | **2.61×** | **1.12×** | **2.25×** |

## 4. Portable Shipped-Plugin Results (`-C target-cpu=x86-64` / `-march=x86-64`, `512` frames)

Runtime 3-way dispatch (**AVX-512F/VL+FMA → AVX2+FMA → scalar `HW_FMA=false`**) enables `gedk_fast` to run at near-native speed even in portable shipped plugins compiled without `-march=native`, beating portable Faust `f64-fm` by **`3.13×`** geomean and portable Faust `f32-fm` by **`2.51×`** geomean!

| Benchmark | `gedk_scal` | `gedk_opt` | `gedk_fast` | C++ `f64` (sc / vec) | C++ `f64-fm`* | Rust `f64`* | C++ `f32-fm`* | `opt` / C++ `f64` | `fast` / `f64-fm` | `fast` / All `f64` | `fast` / `f32-fm` |
|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|
| `01_waveshaper_tanh` | 7.84 | **8.40** | **2.24** | 7.87 / 8.23 | 7.66 | 8.36 | 4.96 | 0.94× | **3.41×** | **3.41×** | **2.21×** |
| `02_one_pole_smooth` | 3.69 | **1.91** | **0.66** | 5.55 / 3.70 | 3.65 | 1.77 | 3.56 | 1.94× | **5.51×** | **2.68×** | **5.38×** |
| `03_biquad_eq4` | 11.21 | **11.64** | **4.43** | 10.76 / 22.94 | 10.36 | 9.84 | 8.70 | 0.92× | **2.34×** | **2.22×** | **1.96×** |
| `04_quad_svf` | 10.69 | **3.24** | **3.29** | 8.36 / 20.27 | 8.32 | 4.90 | 8.05 | 2.58× | **2.53×** | **1.49×** | **2.44×** |
| `05_svf_lfo_mod` | 34.05 | **33.23** | **10.31** | 27.06 / 41.60 | 27.01 | 24.20 | 25.48 | 0.81× | **2.62×** | **2.35×** | **2.47×** |
| `06_lfo_chorus_delay` | 24.08 | **21.13** | **6.97** | 14.78 / 21.02 | 14.78 | 15.46 | 10.82 | 0.70× | **2.12×** | **2.12×** | **1.55×** |
| `07_fdn_reverb` | 6.89 | **2.90** | **2.01** | 4.59 / 3.80 | 3.79 | 3.03 | 3.47 | 1.31× | **1.88×** | **1.51×** | **1.73×** |
| `08_compressor_ff` | 19.97 | **15.39** | **4.64** | 20.68 / 16.06 | 15.35 | 18.17 | 9.73 | 1.04× | **3.31×** | **3.31×** | **2.10×** |
| `09_poly8_synth` | 65.12 | **61.05** | **9.24** | 67.86 / 72.44 | 67.83 | 66.17 | 30.50 | 1.11× | **7.34×** | **7.16×** | **3.30×** |
| `10_polyblep_ladder` | 55.76 | **37.09** | **31.68** | 87.44 / 133.86 | 85.23 | 68.39 | 89.95 | 2.36× | **2.69×** | **2.16×** | **2.84×** |
| `11_modal_bank16` | 24.38 | **11.02** | **7.80** | 24.99 / 81.74 | 25.08 | 24.52 | 19.74 | 2.27× | **3.21×** | **3.14×** | **2.53×** |
| `12_karplus_strong` | 14.83 | **2.05** | **1.15** | 3.88 / 4.12 | 4.12 | 2.33 | 3.83 | 1.89× | **3.57×** | **2.02×** | **3.32×** |

## 5. Portable Low-Latency Block Size (`64` frames = 1.33 ms @ 48 kHz, `x86-64`)

| Benchmark | `gedk_opt` | `gedk_fast` | C++ `f64`* | C++ `f64-fm`* | Rust `f64`* | C++ `f32-fm`* | `fast` / `f64-fm` | `fast` / All `f64` | `fast` / `f32-fm` |
|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|
| `01_waveshaper_tanh` | 8.18 | **2.43** | 7.65 | 7.70 | 7.79 | 4.68 | **3.16×** | **3.14×** | **1.92×** |
| `02_one_pole_smooth` | 2.01 | **0.87** | 3.83 | 3.88 | 1.80 | 3.71 | **4.46×** | **2.07×** | **4.27×** |
| `03_biquad_eq4` | 13.19 | **5.50** | 11.12 | 11.16 | 10.63 | 9.18 | **2.03×** | **1.93×** | **1.67×** |
| `04_quad_svf` | 3.36 | **3.40** | 8.71 | 8.77 | 5.28 | 8.40 | **2.58×** | **1.55×** | **2.47×** |
| `05_svf_lfo_mod` | 33.55 | **10.76** | 27.03 | 27.02 | 24.27 | 25.67 | **2.51×** | **2.25×** | **2.38×** |
| `06_lfo_chorus_delay` | 21.05 | **7.00** | 14.82 | 14.78 | 15.56 | 10.91 | **2.11×** | **2.11×** | **1.56×** |
| `07_fdn_reverb` | 3.23 | **2.27** | 3.93 | 3.95 | 3.00 | 3.59 | **1.74×** | **1.32×** | **1.58×** |
| `08_compressor_ff` | 15.50 | **4.85** | 16.37 | 15.52 | 18.49 | 10.01 | **3.20×** | **3.20×** | **2.07×** |
| `09_poly8_synth` | 61.40 | **9.67** | 68.60 | 68.86 | 67.06 | 30.95 | **7.12×** | **6.94×** | **3.20×** |
| `10_polyblep_ladder` | 38.38 | **32.63** | 86.43 | 85.90 | 68.67 | 90.05 | **2.63×** | **2.10×** | **2.76×** |
| `11_modal_bank16` | 12.00 | **7.69** | 26.73 | 26.70 | 26.41 | 20.22 | **3.47×** | **3.43×** | **2.63×** |
| `12_karplus_strong` | 2.29 | **1.36** | 4.23 | 4.10 | 2.37 | 3.83 | **3.01×** | **1.74×** | **2.81×** |

## 6. Compiler Frontend Speed, Active Passes & Numerical Parity

| Benchmark | `gedk` check+emit (ms) | Faust `-vec` (ms) | Compile Speedup | `gedk` `FastMath` passes | `sat_idx` | Max err `nat opt` | Max err `nat fast` | Max err `por fast` | Max err Faust `f32` |
|---|---:|---:|---:|---|---:|---:|---:|---:|---:|
| `01_waveshaper_tanh` | 20.37 | 8.76 | 0.43× | FMA, ChunkVec-32 | 0 | `1.11e-16` | `2.22e-16` | `2.22e-16` | `1.26e-07` |
| `02_one_pole_smooth` | 1.02 | 9.82 | 9.61× | LA4-1Pole, FMA, ChunkVec-32 | 0 | `5.55e-17` | `1.67e-16` | `1.67e-16` | `4.64e-08` |
| `03_biquad_eq4` | 7.20 | 18.72 | 2.60× | LA4-BiQuad-AVX512, FMA, ChunkVec-32 | 0 | `1.19e-13` | `9.97e-14` | `1.04e-13` | `1.70e-04` |
| `04_quad_svf` | 3.24 | 13.71 | 4.24× | SoA-Lanes, FMA, ChunkVec-32 | 0 | `4.00e-15` | `3.97e-15` | `1.11e-15` | `1.79e-06` |
| `05_svf_lfo_mod` | 2.88 | 13.06 | 4.53× | SoA-Lanes, Faithful-Trig, FMA, ChunkVec-32 | 0 | `7.77e-16` | `7.77e-16` | `6.66e-16` | `2.38e-05` |
| `06_lfo_chorus_delay` | 2.42 | 13.48 | 5.56× | SoA-Lanes, Faithful-Trig, FMA, ChunkVec-32 | 0 | `1.33e-15` | `2.28e-15` | `2.28e-15` | `8.44e-05` |
| `07_fdn_reverb` | 2.50 | 11.44 | 4.58× | FMA, ChunkVec-32 | 0 | `5.55e-17` | `5.55e-17` | `5.55e-17` | `5.29e-08` |
| `08_compressor_ff` | 1.32 | 10.54 | 7.96× | FMA, ChunkVec-32 | 0 | `6.66e-16` | `6.66e-16` | `3.33e-16` | `2.70e-06` |
| `09_poly8_synth` | 5.18 | 17.66 | 3.41× | SoA-Lanes, Faithful-Trig, FMA, ChunkVec-32 | 0 | `3.33e-15` | `3.36e-15` | `3.33e-15` | `7.50e-05` |
| `10_polyblep_ladder` | 18.65 | 84.88 | 4.55× | SoA-Lanes, FMA, ChunkVec-32 | 0 | `4.34e-15` | `4.37e-15` | `4.37e-15` | `3.15e-04` |
| `11_modal_bank16` | 12.64 | 27.71 | 2.19× | SoA-Lanes, FMA, ChunkVec-32 | 0 | `4.24e-15` | `1.22e-14` | `1.14e-14` | `5.88e-06` |
| `12_karplus_strong` | 3.14 | 14.20 | 4.52× | SoA-Lanes, FMA, ChunkVec-32 | 0 | `5.45e-15` | `5.45e-15` | `5.45e-15` | `2.16e-06` |

## 7. Formal Proofs & Compiler Optimizations Landed

### Formal Rattle `#![total]` Proof Crate (`/home/offlineartisan/rattle/prototypes/gedk_faust_opt/`, reusing `//dsp_core`)
- **Track A**: `exp_poly_f64x4`, `log_poly_f64x4`, `tan_poly_f64x4`, `shared_ring_dual_tap` (`shared_ring_dual_tap_bounds`, `shared_ring_dual_tap_equiv_separate`), constructive `ℚ` guard-elision & energy theorems (`denom_ge_one_nonzero`, `svf_denom_ge_one`, `pade_tanh_denom_ge_27`, `hadamard4_energy_preserved`).
- **Track A2**: `ring_window_read4`, `ring_window_write4`, `delay_cut_window_step4`, `ring_window_bounds4`, `ring_window_rbw_indep4`, `ring_window_disjoint4`, `delay_cut_recurrence_equiv`, `tight_ring_cap_sufficient`, `tight_ring_pow2_mask_sufficient`, `tight_ring_live_window_distinct` (`ring_slack = 0`).
- **Verification**: `bazel test //gedk_faust_opt/... //dsp_core/... --nocache_test_results` (**4/4 PASSED**), 0 axioms, 0 duplicates (`dup_scan.py --min 2`), 3 planted-bug rejections verified (`tan_poly_f64x4` FMA swap, weakened RAW `3 <= d`, weakened WAR `d <= 509`).

### Pure-Rust Compiler Optimizations (`crates/gedk-fx-compiler`, zero Rattle dependency)
1. **`faithful_math.rs`**: Branchless vectorizable `exp`, `ln`, `log10`, `log2`, `tan`, and portable `gedk_fma<const HW_FMA: bool>` (`<= 1 ULP` on `exp`/`ln`/`log2`/`tan`, `<= 2 ULP` on `log10` for both `HW_FMA = true` and `false`).
2. **`interval_fixpoint.rs` + `emit_rust.rs`**: Sound half-bounded intervals (`Abs`/`Exp`/`Sqr`/`Sqrt`, `a == b` square), 0-ULP guard elision (`Div`, `InvSqrt`, `Sqrt`, `Log`/`Log10`/`Log2`), and fused `Select(Cmp)`.
3. **`opt.rs`**: Pass E1 tight ring-buffer capacities (`ring_slack = 0`, `storage_max` tightened without breaking `dp.max_delay`), `detect_fmas` ignoring delay-fed `RecPrev` lanes, and FastMath associative `Mul(inv, Mul(x, Const(c))) -> Mul(x, Mul(inv, Const(c)))` hoisting (`0.5*(1-damp)`, `0.5*wet`).
4. **`emit_rust.rs`**:
   - 3-way runtime **AVX-512F/VL+FMA → AVX2+FMA → scalar `HW_FMA=false`** dispatch (turning portable `gedk_fast` from `0.45×` into **`3.13×`**!).
   - Direct output writes (`__out_dir_*`), shared SoA multi-tap ring buffers (`del_soa`), inline `+16B`-staggered `[f64; cap + 2]` small non-SoA rings, and `#[cold]` chunked fallback separation.
   - **Pass E2 + F2 `DirectDelayDecoupledSoaFastPath`** with Phase-2/Phase-3 fused ring writes (zero `memcpy@PLT`, zero `zmm` spills, zero `CHUNK` scratch) — `12_karplus_strong` hits **`1.06 ns`** native / **`1.15 ns`** portable (`gedk_opt`: **`1.17 ns`**).
   - **Pass F1 + F3 Contiguous Delay-Cut Direct Single-SCC** (8-wide AVX-512 Phase-1 Hadamard/output + lean AVX2 Phase-2 1-pole dampers, zero `vgatherqpd`) — `07_fdn_reverb` hits **`2.50 ns`** native / **`2.01 ns`** portable.
