# `gedk` vs Faust — `rattle-dsp-flow` Ledger

## Stage 1: Scope, Shipped Baselines, Oracle & Contract

- **Goal**: Iteratively apply `rattle-dsp-flow` (formal Rattle/AnTT proofs + roofline SIMD/algorithmic optimization + pure-Rust backport into `crates/gedk-fx-compiler`) until `gedk` beats Faust in **every one of the 12 tested DSP categories** across all Faust `f64` backends, Faust `f32 -ffast-math`, and portable `x86-64` builds.
- **Final Status**: **12/12 CLEAN SWEEP** achieved on **both** Native (`-march=native`) and Portable (`-C target-cpu=x86-64`), at **both** `@512` and `@64` frames, against **All Faust `f64`**, **Faust C++ `f64-fm`**, and **Faust C++ `f32-fm`**.
- **Host Processor**: `AMD Ryzen 9 7900X3D 12-Core Processor` (Zen 4: AVX-512F/VL + AVX2 + FMA, pinned **CPU-2** for final sweeps; initial Stage 2 baseline measured prior to CPU pinning).
- **Toolchains**:
  - Faust `2.88.0` (LLVM 23.1.1)
  - Clang `23.1.5` (`-std=c++17 -O3`)
  - Rust `1.100.1 (20ddd0171 2026-11-25)` (`opt-level=3`, `codegen-units=1`)
  - Rattle formal proof crate: `/home/offlineartisan/rattle/prototypes/gedk_faust_opt/` (reusing `//dsp_core`)
- **Shipped Faust Builds (reference bars)**:
  1. `faust-cpp-f64-strict` (`faust -lang cpp -double`, `min(scal, -vec -vs 32)`, `clang++ -O3 -march=native -fno-math-errno`)
  2. `faust-cpp-f64-fast` (`faust -lang cpp -double`, `min(scal, -vec -vs 32)`, `clang++ -O3 -march=native -ffast-math`)
  3. `faust-rust-f64` (`faust -lang rust -double`, `min(scal, -vec -vs 32)`, `rustc -C opt-level=3 -C target-cpu=native`)
  4. `faust-cpp-f32-fast` (`faust -lang cpp -single`, `min(scal, -vec -vs 32)`, `clang++ -O3 -march=native -ffast-math`) — default single-precision Faust ceiling
  5. `portable x86-64` (symmetric `-march=x86-64` / `-C target-cpu=x86-64` shipped-plugin comparison)
- **Call Shape**: Block-oriented audio callback `process_block(inputs, outputs, frames)` at `48,000 Hz`, tested at `512` frames (DAW default) and `64` frames (1.33 ms low-latency live).
- **Numerical Contract**:
  - `gedk` `Optimized` mode: **Regime B** — `0 ULP` bit-exact vs `Unoptimized` and `GraphInterpreter` across arbitrary block splits (`[17, 64, 128, 31, 512, 7, 256]`), `<= 1.29e-13` max abs error vs Faust strict `f64` oracle.
  - `gedk` `FastMath` mode: **Regime C** — algebraic equivalence over `ℚ` / exact lane-wise IEEE-754 `f64x4` proofs in Rattle, `0` NaN/Inf, `<= 1.04e-13` max abs error vs Faust strict `f64` oracle across all 12 workloads (`<= 1 ULP` on `exp`/`ln`/`log2`/`tan`, `<= 2 ULP` on `log10` for both `HW_FMA = true` and `false`).
- **Frozen Oracle**: `benchmarks/faust-vs-gedk/oracle/` (4,096-frame raw `f64` reference outputs + `sha256sums.txt` from `faust_cpp_scal_f64` on deterministic active broadband + multi-sine stimulus).

## Stage 2: Initial Baseline Floor (Pre-Optimization Snapshot)

Preserved from the initial pre-optimization sweep (`@512` frames, median ns/sample, lower is better):

| # | Workload | Category | `gedk_opt` | `gedk_fast` | Faust C++ `f64` | Faust C++ `f64-fm` | Faust Rust `f64` | Faust C++ `f32-fm` | Initial Status (`gedk_fast` vs all `f64` / `f32`) |
|---|---|---|---:|---:|---:|---:|---:|---:|---|
| 01 | `01_waveshaper_tanh` | Stateless SIMD | 7.59 | 7.53 | 7.43 | 7.64 | **6.75** | **4.42** | BEHIND Faust Rust & `f32` |
| 02 | `02_one_pole_smooth` | 1-Pole IIR | 2.04 | **0.70** | 3.05 | 3.01 | 1.89 | 2.88 | WINNING ALL (4.29×) |
| 03 | `03_biquad_eq4` | Cascaded Biquad | 11.28 | **4.15** | 7.73 | 7.74 | 8.21 | 7.58 | `fast` WINNING ALL (1.87×); `opt` behind |
| 04 | `04_quad_svf` | Parallel ZDF SVF | 4.91 | **3.46** | 7.23 | 7.20 | 4.71 | 7.69 | WINNING ALL (2.08×) |
| 05 | `05_svf_lfo_mod` | Time-Varying IIR | 34.97 | 30.37 | 27.17 | 27.05 | 26.93 | **24.67** | BEHIND ALL FAUST |
| 06 | `06_lfo_chorus_delay` | Modulated Delay | 14.38 | **7.13** | 13.03 | 12.89 | 15.08 | 9.12 | `fast` WINNING ALL (1.81×); `opt` behind |
| 07 | `07_fdn_reverb` | Delay Network | 3.27 | 3.02 | 3.49 | 3.53 | **2.99** | 3.43 | BEHIND Faust Rust (by 0.03 ns) |
| 08 | `08_compressor_ff` | Dynamics / Nonlinear | 15.26 | 15.26 | 16.91 | **11.98** | 17.14 | **7.08** | BEHIND Faust `f64-fm` & `f32` |
| 09 | `09_poly8_synth` | Poly Synth + Trig | 61.87 | **9.21** | 65.88 | 66.29 | 74.23 | 33.61 | WINNING ALL (7.20×) |
| 10 | `10_polyblep_ladder` | Nonlinear Synth | 34.70 | **32.16** | 57.83 | 55.99 | 81.54 | 54.45 | WINNING ALL (1.74×) |
| 11 | `11_modal_bank16` | Wide Filter Bank | 10.80 | **6.45** | 16.38 | 16.73 | 28.37 | 15.87 | WINNING ALL (2.59×) |
| 12 | `12_karplus_strong` | Physical Modeling | 3.05 | 2.82 | 3.27 | 3.27 | **1.74** | 2.98 | BEHIND Faust Rust (`1.74 ns`) |

- **Initial Native `@512` Geomean**: `gedk_opt` vs Faust C++ strict `f64` = **1.11×**; `gedk_fast` vs Faust C++ `f64-fm` = **1.77×**; `gedk_fast` vs Faust `f32-fm` = **1.45×**.
- **Initial Portable `x86-64` `@512` Geomean**: `gedk_opt` = **1.24×**; `gedk_fast` = **0.45×** (due to software `libm::fma()` PLT calls when static `+fma` is disabled).

## Subsystem Partition & Disjoint Track Ownership

- **Track A / A2 (`/home/offlineartisan/rattle/prototypes/gedk_faust_opt/`)**: `#![total]` Rattle formal proof crates (`base`, `opt`, top-level re-exports) reusing `//dsp_core` — exact `f64x4` faithful math polynomials, shared dual-tap ring buffers, constructive `ℚ` guard-elision & energy theorems, delay-cut window equivalence (`m <= d < cap`), and tight zero-slack ring bounds (`ring_slack = 0`).
- **Track B (`crates/gedk-fx-compiler/src/functional/faithful_math.rs`, `tests/faithful_math_accuracy.rs`)**: Pure-Rust branchless vectorizable `exp`, `ln`, `log10`, `log2`, `tan`, and portable `gedk_fma<const HW_FMA: bool>` (zero Rattle dependency).
- **Track C (`benchmarks/faust-vs-gedk/src/main.rs`, `oracle/`)**: Frozen oracle generator/verifier (`--freeze-oracle`, SHA-256 digests), pinned CPU-2 runner, and 12-category win/loss scorecard across all Faust backends.
- **Track D / E / F (`crates/gedk-fx-compiler/src/functional/{interval_fixpoint.rs, opt.rs, emit_rust.rs}`)**: Pure-Rust compiler backport and optimization passes — sound half-bounded intervals & 0-ULP guard elision, tight ring-buffer capacities (`ring_slack = 0`), `detect_fmas` ignoring delay-fed `RecPrev` lanes, FastMath associative hoisting, 3-way runtime AVX-512/AVX2+FMA/scalar dispatch, direct output writes, shared SoA multi-tap rings, inline `+16B`-staggered small non-SoA rings, `#[cold]` chunked fallback separation, Pass E2 + F2 `DirectDelayDecoupledSoaFastPath`, and Pass F1 + F3 Contiguous Delay-Cut Direct Single-SCC.

## Iteration Log

### Iteration 0 — Stage 1 Oracle Freeze & Scorecard Harness
- Upgraded `benchmarks/faust-vs-gedk/src/main.rs` with `--freeze-oracle`, byte-exact oracle drift checking (`oracle=OK(0B)`), and 12-category Faust Victory Scorecard (`@512` and `@64`).
- Froze all 12 golden `f64` oracle files + `oracle/sha256sums.txt` under `benchmarks/faust-vs-gedk/oracle/`.
- Tightened `crates/gedk-fx-compiler/src/functional/interval_fixpoint.rs` with `a == b` square non-negativity, half-bounded `Abs`/`Exp`/`Sqr`/`Sqrt`, and IEEE-754-sound half-bound propagation.

### Iteration 1 — Track A: Formal Rattle Proofs (`//gedk_faust_opt`)
- Proved `#![total]` Rattle crate `/home/offlineartisan/rattle/prototypes/gedk_faust_opt/` reusing `//dsp_core` with **0 axioms** and **0 duplicates** (`dup_scan.py --min 2`).
- Proved scalar + `f64x4` exact lane-wise contracts for `exp_poly_f64x4`, `log_poly_f64x4`, `tan_poly_f64x4`, plus `shared_ring_dual_tap` (`shared_ring_dual_tap_bounds`, `shared_ring_dual_tap_equiv_separate`) and constructive `ℚ` guard-elision & energy theorems (`denom_ge_one_nonzero`, `svf_denom_ge_one`, `pade_tanh_denom_ge_27`, `hadamard4_energy_preserved`).
- Planted-bug rejection #1 verified: `tan_poly_f64x4` FMA operand swap rejected by AnTT proof check.

### Iteration 2 — Track B: Pure-Rust Faithful `f64` Math Kernels (`faithful_math.rs`)
- Implemented branchless vectorizable `gedk_fma<const HW_FMA: bool>`, `exp`, `ln`, `log10`, `log2`, and `tan` kernels in `crates/gedk-fx-compiler/src/functional/faithful_math.rs` with `tests/faithful_math_accuracy.rs`.
- Verified accuracy for **both** `HW_FMA = true` and `HW_FMA = false`: `<= 1 ULP` on `exp`/`ln`/`log2`/`tan`, `<= 2 ULP` on `log10`.

### Iteration 3 — Track D1–D5: Faithful Math, Guard Elision, Shared Rings & 3-Way Runtime Dispatch
- Integrated `faithful_math.rs` lowering, interval-proven 0-ULP guard elision (`Div`, `InvSqrt`, `Sqrt`, `Log`/`Log10`/`Log2`), fused `Select(Cmp)`, direct output writes (`__out_dir_*`), shared SoA multi-tap ring buffers (`del_soa`), and 3-way runtime **AVX-512F/VL+FMA → AVX2+FMA → scalar `HW_FMA=false`** dispatch in `emit_rust.rs`.
- Immediately flipped `01_waveshaper_tanh`, `05_svf_lfo_mod`, and `08_compressor_ff` into decisive wins (`3×` faster on native) and eliminated the portable `libm::fma` regression (**0.45× → 3.13×** on portable `@512`!).
- Root-cause `objdump -d` on the last two holdouts (`07_fdn_reverb` and `12_karplus_strong`) isolated unused `ring_slack = 32`, `memcpy@PLT` / `zmm` spills, `CHUNK` scratch overhead, and gather-bound monolithic `RecursiveScc` loops.

### Iteration 4 — Track A2: Formal Rattle Proofs for Delay-Cut & Tight Ring Windows
- Extended `//gedk_faust_opt` with `#![total]` `ring_window_read4`, `ring_window_write4`, `delay_cut_window_step4`, and constructive theorems `ring_window_bounds4`, `ring_window_rbw_indep4`, `ring_window_disjoint4`, `delay_cut_recurrence_equiv`, `tight_ring_cap_sufficient`, `tight_ring_pow2_mask_sufficient`, and `tight_ring_live_window_distinct` (`ring_slack = 0`).
- Planted-bug rejections #2 and #3 verified: weakened RAW (`3 <= d`) and weakened WAR (`d <= 509`) bounds rejected by AnTT proof check.
- Final Bazel verification: `bazel test //gedk_faust_opt/... //dsp_core/... --nocache_test_results` (**4/4 PASSED**), 0 axioms, 0 duplicates (`dup_scan.py --min 2`).

### Iteration 5 — Track E & F: Zero-Slack Rings, Decoupled Delay-Cut & Final 12/12 Clean Sweep
- **Pass E1 (`opt.rs`)**: Tight ring-buffer capacities (`ring_slack = 0`, `storage_max` tightened without breaking `dp.max_delay`), `detect_fmas` ignoring delay-fed `RecPrev` lanes, and FastMath associative `Mul(inv, Mul(x, Const(c))) -> Mul(x, Mul(inv, Const(c)))` hoisting (`0.5*(1-damp)`, `0.5*wet`).
- **Layout & Cold-Path Separation (`emit_rust.rs`)**: Inline `+16B`-staggered `[f64; cap + 2]` small non-SoA rings and `#[cold]` chunked fallback separation.
- **Pass E2 + F2 (`emit_rust.rs`)**: `DirectDelayDecoupledSoaFastPath` with Phase-2/Phase-3 fused ring writes (zero `memcpy@PLT`, zero `zmm` spills, zero `CHUNK` scratch) — drove `12_karplus_strong` down from `2.82 ns` to **`1.06 ns`** native (`1.15 ns` portable) and `gedk_opt` from `3.05 ns` to **`1.17 ns`**!
- **Pass F1 + F3 (`emit_rust.rs`)**: Contiguous Delay-Cut Direct Single-SCC (8-wide AVX-512 Phase-1 Hadamard/output + lean AVX2 Phase-2 1-pole dampers, zero `vgatherqpd`) — drove `07_fdn_reverb` down from `3.02 ns` to **`2.50 ns`** native (**`2.01 ns`** portable)!

## Stage 3: Final Verification & Before-vs-After Summary (`@512` frames)

- **`cargo test -p gedk-fx-compiler --release`**: **45/45 PASSED**, 0 warnings (zero Rattle dependency).
- **Frozen SHA-256 oracles** (`benchmarks/faust-vs-gedk/oracle/sha256sums.txt`): **12/12 `OK`**.
- **Native `--parity-only`**: **12/12 byte-exact (`0B` drift)**; max abs error vs Faust strict `f64` oracle: `gedk_opt <= 1.19e-13`, `gedk_fast <= 9.97e-14`.
- **Portable**: **12/12 within `<= 3.9e-14` vs native FMA oracle**; max abs error vs Faust strict `f64` oracle: `gedk_opt <= 1.29e-13`, `gedk_fast <= 1.04e-13`.
- **Bounds checks (`gedk_sat_idx`)**: **0 emitted** across all 12 workloads (native & portable).

| # | Workload | Native `gedk_fast` (Before → After) | Native `gedk_opt` (Before → After) | Portable `gedk_fast` (Before → After) | Final Nat vs All `f64` | Final Nat vs `f32-fm` | Final Por vs All `f64` |
|---|---|---|---|---|---:|---:|---:|
| 01 | `01_waveshaper_tanh` | 7.53 → **2.28** (3.30×) | 7.59 → **8.18** (0.93×) | 10.70 → **2.24** (4.77×) | **3.38×** | **1.90×** | **3.41×** |
| 02 | `02_one_pole_smooth` | 0.70 → **0.66** (1.06×) | 2.04 → **1.89** (1.08×) | 7.67 → **0.66** (11.58×) | **2.66×** | **4.22×** | **2.68×** |
| 03 | `03_biquad_eq4` | 4.15 → **4.03** (1.03×) | 11.28 → **10.61** (1.06×) | 4.70 → **4.43** (1.06×) | **1.88×** | **1.81×** | **2.22×** |
| 04 | `04_quad_svf` | 3.46 → **3.14** (1.10×) | 4.91 → **4.58** (1.07×) | 39.97 → **3.29** (12.13×) | **1.41×** | **2.32×** | **1.49×** |
| 05 | `05_svf_lfo_mod` | 30.37 → **9.99** (3.04×) | 34.97 → **32.75** (1.07×) | 86.86 → **10.31** (8.43×) | **2.53×** | **2.35×** | **2.35×** |
| 06 | `06_lfo_chorus_delay` | 7.13 → **6.95** (1.03×) | 14.38 → **13.82** (1.04×) | 86.23 → **6.97** (12.36×) | **1.88×** | **1.23×** | **2.12×** |
| 07 | `07_fdn_reverb` | 3.02 → **2.50** (1.21×) | 3.27 → **2.86** (1.14×) | 18.96 → **2.01** (9.43×) | **1.16×** | **1.39×** | **1.51×** |
| 08 | `08_compressor_ff` | 15.26 → **4.68** (3.26×) | 15.26 → **15.79** (0.97×) | 23.50 → **4.64** (5.06×) | **2.41×** | **1.46×** | **3.31×** |
| 09 | `09_poly8_synth` | 9.21 → **9.22** (1.00×) | 61.87 → **58.87** (1.05×) | 271.84 → **9.24** (29.42×) | **6.99×** | **3.45×** | **7.16×** |
| 10 | `10_polyblep_ladder` | 32.16 → **31.31** (1.03×) | 34.70 → **33.68** (1.03×) | 153.06 → **31.68** (4.83×) | **1.71×** | **1.59×** | **2.16×** |
| 11 | `11_modal_bank16` | 6.45 → **6.82** (0.95×) | 10.80 → **9.83** (1.10×) | 186.84 → **7.80** (23.95×) | **2.42×** | **2.34×** | **3.14×** |
| 12 | `12_karplus_strong` | 2.82 → **1.06** (2.65×) | 3.05 → **1.17** (2.60×) | 19.06 → **1.15** (16.53×) | **1.74×** | **2.76×** | **2.02×** |

### Final Scorecard & Geometric Mean Speedups (Pinned CPU-2)

| Comparison | Native `@512` | Native `@64` | Portable `@512` | Portable `@64` |
|---|---:|---:|---:|---:|
| **`gedk_fast` vs All Faust `f64`** | **2.24× (12/12)** | **2.03× (12/12)** | **2.54× (12/12)** | **2.39× (12/12)** |
| **`gedk_fast` vs Faust C++ `f64-fm`** | **2.60× (12/12)** | **2.40× (12/12)** | **3.13× (12/12)** | **2.95× (12/12)** |
| **`gedk_fast` vs Faust Rust `f64`** | **2.49× (12/12)** | **2.25× (12/12)** | **2.61× (12/12)** | **2.44× (12/12)** |
| **`gedk_fast` (`f64`) vs Faust C++ `f32-fm`** | **2.09× (12/12)** | **1.94× (12/12)** | **2.51× (12/12)** | **2.34× (12/12)** |
| **`gedk_opt` (0-ULP) vs Faust C++ strict `f64`** | **1.24× (8/12)** | **1.23× (8/12)** | **1.35× (8/12)** | **1.33× (8/12)** |
| **`gedk_opt` (0-ULP) vs Faust Rust `f64`** | **1.15× (7/12)** | **1.12× (9/12)** | **1.12× (7/12)** | **1.09× (6/12)** |

- **Self-Speedup Geomean (Baseline → Final `@512`)**: Native `gedk_fast` **1.50×**, Native `gedk_opt` **1.13×**, Portable `gedk_fast` **8.74×** (up to **29.42×** on `09_poly8_synth`!).
