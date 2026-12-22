use std::env;
use std::fmt::Write as _;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Instant;

use gedk_fx_compiler::functional::FunctionalOptMode;
use gedk_fx_compiler::{FsModules, NativeDspOptions};
use serde::Serialize;

struct BenchSpec {
    id: &'static str,
    title: &'static str,
    category: &'static str,
    gedk_file: &'static str,
    faust_file: &'static str,
    inputs: usize,
    outputs: usize,
}

const BENCHMARKS: &[BenchSpec] = &[
    BenchSpec {
        id: "01_waveshaper_tanh",
        title: "Waveshaper Tanh",
        category: "Stateless SIMD",
        gedk_file: "01_waveshaper_tanh.gedk",
        faust_file: "01_waveshaper_tanh.dsp",
        inputs: 2,
        outputs: 2,
    },
    BenchSpec {
        id: "02_one_pole_smooth",
        title: "One-Pole Smooth",
        category: "1-Pole IIR",
        gedk_file: "02_one_pole_smooth.gedk",
        faust_file: "02_one_pole_smooth.dsp",
        inputs: 2,
        outputs: 2,
    },
    BenchSpec {
        id: "03_biquad_eq4",
        title: "4-Band Parametric EQ",
        category: "Cascaded Biquad",
        gedk_file: "03_biquad_eq4.gedk",
        faust_file: "03_biquad_eq4.dsp",
        inputs: 2,
        outputs: 2,
    },
    BenchSpec {
        id: "04_quad_svf",
        title: "Quad Resonant SVF",
        category: "Parallel ZDF SVF",
        gedk_file: "04_quad_svf.gedk",
        faust_file: "04_quad_svf.dsp",
        inputs: 4,
        outputs: 4,
    },
    BenchSpec {
        id: "05_svf_lfo_mod",
        title: "Audio-Rate LFO SVF",
        category: "Time-Varying IIR",
        gedk_file: "05_svf_lfo_mod.gedk",
        faust_file: "05_svf_lfo_mod.dsp",
        inputs: 2,
        outputs: 2,
    },
    BenchSpec {
        id: "06_lfo_chorus_delay",
        title: "LFO Chorus Delay",
        category: "Modulated Delay",
        gedk_file: "06_lfo_chorus_delay.gedk",
        faust_file: "06_lfo_chorus_delay.dsp",
        inputs: 2,
        outputs: 2,
    },
    BenchSpec {
        id: "07_fdn_reverb",
        title: "4x4 Hadamard FDN Reverb",
        category: "Delay Network",
        gedk_file: "07_fdn_reverb.gedk",
        faust_file: "07_fdn_reverb.dsp",
        inputs: 2,
        outputs: 2,
    },
    BenchSpec {
        id: "08_compressor_ff",
        title: "Feed-Forward Compressor",
        category: "Dynamics / Nonlinear",
        gedk_file: "08_compressor_ff.gedk",
        faust_file: "08_compressor_ff.dsp",
        inputs: 2,
        outputs: 2,
    },
    BenchSpec {
        id: "09_poly8_synth",
        title: "Poly8 Synth Bank",
        category: "Poly Synth + Trig",
        gedk_file: "09_poly8_synth.gedk",
        faust_file: "09_poly8_synth.dsp",
        inputs: 2,
        outputs: 2,
    },
    BenchSpec {
        id: "10_polyblep_ladder",
        title: "PolyBLEP Saw + Ladder",
        category: "Nonlinear Synth",
        gedk_file: "10_polyblep_ladder.gedk",
        faust_file: "10_polyblep_ladder.dsp",
        inputs: 2,
        outputs: 2,
    },
    BenchSpec {
        id: "11_modal_bank16",
        title: "16-Mode Modal Bank",
        category: "Wide Filter Bank",
        gedk_file: "11_modal_bank16.gedk",
        faust_file: "11_modal_bank16.dsp",
        inputs: 2,
        outputs: 2,
    },
    BenchSpec {
        id: "12_karplus_strong",
        title: "Karplus-Strong String",
        category: "Physical Modeling",
        gedk_file: "12_karplus_strong.gedk",
        faust_file: "12_karplus_strong.dsp",
        inputs: 2,
        outputs: 2,
    },
];

#[derive(Serialize)]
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

fn count_non_def(src: &str, needle: &str, def_prefix: &str) -> usize {
    src.lines()
        .filter(|l| !l.trim_start().starts_with(def_prefix))
        .map(|l| l.matches(needle).count())
        .sum()
}

fn detect_gedk_passes(src: &str) -> Vec<String> {
    let mut passes = Vec::new();
    if src.contains("fn gedk_one_pole_la4_hs_f64") {
        passes.push("LA4-1Pole".to_string());
    }
    if src.contains("fn gedk_biquad_ss_la4_f64") || src.contains("fn gedk_biquad_ss_la4_dual_f64") {
        passes.push("LA4-BiQuad-AVX512".to_string());
    }
    if src.contains("gedk_soa_lss_direct_") || src.contains("gedk_soa_lss_") {
        passes.push("SoA-LSS".to_string());
    }
    if src.contains("fn gedk_soa_stage_") {
        passes.push("SoA-Lanes".to_string());
    }
    if src.contains("gedk_sin_faithful_f64(") || src.contains("gedk_cos_faithful_f64(") {
        passes.push("Faithful-Trig".to_string());
    }
    if src.contains(".mul_add(") {
        passes.push("FMA".to_string());
    }
    if src.contains("const CHUNK: usize") || src.contains("while off < num_frames") {
        passes.push("ChunkVec-32".to_string());
    }
    passes
}

fn run_faust(dsp_path: &Path, out_path: &Path, args: &[&str]) -> f64 {
    let t0 = Instant::now();
    let status = Command::new("faust")
        .args(args)
        .arg("-o")
        .arg(out_path)
        .arg(dsp_path)
        .status()
        .expect("failed to execute `faust` — ensure faust is installed on PATH");
    assert!(
        status.success(),
        "faust failed on {} with args {:?}",
        dsp_path.display(),
        args
    );
    t0.elapsed().as_secs_f64() * 1000.0
}

fn write_cpp_wrapper(
    cpp_path: &Path,
    hdr_name: &str,
    class_name: &str,
    sym_prefix: &str,
    float_type: &str,
) {
    let src = format!(
        r#"#define FAUSTFLOAT {float_type}
#include <faust/dsp/dsp.h>
#include <faust/gui/meta.h>
#include <faust/gui/UI.h>
#include <algorithm>
#include <cmath>
#include <cstddef>
#include <cstdint>

using std::min;
using std::max;

#include "{hdr_name}"

extern "C" {{
void* {sym_prefix}_new(int sr) {{
    auto* d = new {class_name}();
    d->init(sr);
    return static_cast<void*>(d);
}}

void {sym_prefix}_free(void* p) {{
    delete static_cast<{class_name}*>(p);
}}

void {sym_prefix}_clear(void* p) {{
    static_cast<{class_name}*>(p)->instanceClear();
}}

size_t {sym_prefix}_size() {{
    return sizeof({class_name});
}}

void {sym_prefix}_compute(void* p, int count, {float_type}** inputs, {float_type}** outputs) {{
    static_cast<{class_name}*>(p)->{class_name}::compute(count, inputs, outputs);
}}
}}
"#
    );
    fs::write(cpp_path, src).expect("write C++ wrapper");
}

fn main() {
    let manifest_dir = PathBuf::from(env::var("CARGO_MANIFEST_DIR").unwrap());
    let out_dir = PathBuf::from(env::var("OUT_DIR").unwrap());
    let gedk_dir = manifest_dir.join("dsp/gedk");
    let faust_dir = manifest_dir.join("dsp/faust");

    let gen_gedk_dir = out_dir.join("gedk_gen");
    let gen_faust_cpp_dir = out_dir.join("faust_cpp_gen");
    let gen_faust_rs_dir = out_dir.join("faust_rs_gen");
    fs::create_dir_all(&gen_gedk_dir).unwrap();
    fs::create_dir_all(&gen_faust_cpp_dir).unwrap();
    fs::create_dir_all(&gen_faust_rs_dir).unwrap();

    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-changed=dsp");
    println!("cargo:rerun-if-changed=../../crates/gedk-fx-compiler/src");

    let portable_mode = env::var("GEDK_BENCH_PORTABLE").is_ok_and(|v| v == "1");
    let cpp_arch_flag = if portable_mode { "-march=x86-64" } else { "-march=native" };

    let modules = FsModules::new(&gedk_dir);

    let mut cpp_f64_strict = Vec::new();
    let mut cpp_f64_fast = Vec::new();
    let mut cpp_f32_strict = Vec::new();
    let mut cpp_f32_fast = Vec::new();

    let mut registry_rs = String::new();
    let mut stats_list: Vec<CompileStats> = Vec::new();

    writeln!(
        registry_rs,
        "// Auto-generated by build.rs — do not edit.\n"
    )
    .unwrap();

    for b in BENCHMARKS {
        let gedk_path = gedk_dir.join(b.gedk_file);
        let faust_path = faust_dir.join(b.faust_file);
        println!("cargo:rerun-if-changed={}", gedk_path.display());
        println!("cargo:rerun-if-changed={}", faust_path.display());

        // 1. Compile gedk in 3 modes: NormalizedScalar, Optimized, FastMath
        let t_chk = Instant::now();
        let checked = gedk_fx_compiler::check_program(b.gedk_file, &modules)
            .unwrap_or_else(|diags| panic!("gedk check failed for {}:\n{diags:?}", b.gedk_file));
        let gedk_check_ms = t_chk.elapsed().as_secs_f64() * 1000.0;

        let make_opts = |mode: FunctionalOptMode| NativeDspOptions {
            functional_mode: mode,
            compiled_dsp_trait: Some("::gedk_fx_spec::CompiledDsp".to_string()),
            ..NativeDspOptions::default()
        };

        let dsp_scal = checked
            .emit_native_dsp(&make_opts(FunctionalOptMode::NormalizedScalar))
            .unwrap_or_else(|d| panic!("gedk emit NormalizedScalar failed for {}: {d:?}", b.id));

        let t_opt = Instant::now();
        let dsp_opt = checked
            .emit_native_dsp(&make_opts(FunctionalOptMode::Optimized))
            .unwrap_or_else(|d| panic!("gedk emit Optimized failed for {}: {d:?}", b.id));
        let gedk_emit_opt_ms = t_opt.elapsed().as_secs_f64() * 1000.0;

        let t_fast = Instant::now();
        let dsp_fast = checked
            .emit_native_dsp(&make_opts(FunctionalOptMode::FastMath))
            .unwrap_or_else(|d| panic!("gedk emit FastMath failed for {}: {d:?}", b.id));
        let gedk_emit_fast_ms = t_fast.elapsed().as_secs_f64() * 1000.0;

        let strip_inner_attr = |s: &str| s.replace("#![allow(warnings)]\n", "");
        fs::write(
            gen_gedk_dir.join(format!("{}_scal.rs", b.id)),
            strip_inner_attr(&dsp_scal.rust),
        )
        .unwrap();
        fs::write(
            gen_gedk_dir.join(format!("{}_opt.rs", b.id)),
            strip_inner_attr(&dsp_opt.rust),
        )
        .unwrap();
        fs::write(
            gen_gedk_dir.join(format!("{}_fast.rs", b.id)),
            strip_inner_attr(&dsp_fast.rust),
        )
        .unwrap();

        // 2. Compile Faust -> C++ variants
        // f64 scalar (shared header for strict + fast)
        let cls_scal_f64 = format!("Faust_{}_scal_f64", b.id);
        let hdr_scal_f64 = format!("{}_scal_f64.hpp", b.id);
        let faust_emit_cpp_scal_ms = run_faust(
            &faust_path,
            &gen_faust_cpp_dir.join(&hdr_scal_f64),
            &["-lang", "cpp", "-double", "-cn", &cls_scal_f64],
        );

        let cpp_scal_strict = gen_faust_cpp_dir.join(format!("{}_scal_f64_strict.cpp", b.id));
        write_cpp_wrapper(
            &cpp_scal_strict,
            &hdr_scal_f64,
            &cls_scal_f64,
            &format!("faust_{}_cpp_scal_f64", b.id),
            "double",
        );
        cpp_f64_strict.push(cpp_scal_strict);

        let cpp_scal_fast = gen_faust_cpp_dir.join(format!("{}_scal_f64_fast.cpp", b.id));
        write_cpp_wrapper(
            &cpp_scal_fast,
            &hdr_scal_f64,
            &cls_scal_f64,
            &format!("faust_{}_cpp_scal_fast_f64", b.id),
            "double",
        );
        cpp_f64_fast.push(cpp_scal_fast);

        // f64 -vec -vs 32 (shared header for strict + fast)
        let cls_vec_f64 = format!("Faust_{}_vec_f64", b.id);
        let hdr_vec_f64 = format!("{}_vec_f64.hpp", b.id);
        let faust_emit_cpp_vec_ms = run_faust(
            &faust_path,
            &gen_faust_cpp_dir.join(&hdr_vec_f64),
            &[
                "-lang",
                "cpp",
                "-double",
                "-vec",
                "-vs",
                "32",
                "-cn",
                &cls_vec_f64,
            ],
        );
        let faust_cpp_vec_src =
            fs::read_to_string(gen_faust_cpp_dir.join(&hdr_vec_f64)).unwrap_or_default();

        let cpp_vec_strict = gen_faust_cpp_dir.join(format!("{}_vec_f64_strict.cpp", b.id));
        write_cpp_wrapper(
            &cpp_vec_strict,
            &hdr_vec_f64,
            &cls_vec_f64,
            &format!("faust_{}_cpp_vec_f64", b.id),
            "double",
        );
        cpp_f64_strict.push(cpp_vec_strict);

        let cpp_vec_fast = gen_faust_cpp_dir.join(format!("{}_vec_f64_fast.cpp", b.id));
        write_cpp_wrapper(
            &cpp_vec_fast,
            &hdr_vec_f64,
            &cls_vec_f64,
            &format!("faust_{}_cpp_vec_fast_f64", b.id),
            "double",
        );
        cpp_f64_fast.push(cpp_vec_fast);

        // f32 scalar fast + f32 -vec strict & fast
        let cls_scal_f32 = format!("Faust_{}_scal_f32", b.id);
        let hdr_scal_f32 = format!("{}_scal_f32.hpp", b.id);
        run_faust(
            &faust_path,
            &gen_faust_cpp_dir.join(&hdr_scal_f32),
            &["-lang", "cpp", "-single", "-cn", &cls_scal_f32],
        );
        let cpp_scal_f32_fast = gen_faust_cpp_dir.join(format!("{}_scal_f32_fast.cpp", b.id));
        write_cpp_wrapper(
            &cpp_scal_f32_fast,
            &hdr_scal_f32,
            &cls_scal_f32,
            &format!("faust_{}_cpp_scal_fast_f32", b.id),
            "float",
        );
        cpp_f32_fast.push(cpp_scal_f32_fast);

        let cls_vec_f32 = format!("Faust_{}_vec_f32", b.id);
        let hdr_vec_f32 = format!("{}_vec_f32.hpp", b.id);
        run_faust(
            &faust_path,
            &gen_faust_cpp_dir.join(&hdr_vec_f32),
            &[
                "-lang",
                "cpp",
                "-single",
                "-vec",
                "-vs",
                "32",
                "-cn",
                &cls_vec_f32,
            ],
        );
        let cpp_vec_f32_strict = gen_faust_cpp_dir.join(format!("{}_vec_f32_strict.cpp", b.id));
        write_cpp_wrapper(
            &cpp_vec_f32_strict,
            &hdr_vec_f32,
            &cls_vec_f32,
            &format!("faust_{}_cpp_vec_f32", b.id),
            "float",
        );
        cpp_f32_strict.push(cpp_vec_f32_strict);

        let cpp_vec_f32_fast = gen_faust_cpp_dir.join(format!("{}_vec_f32_fast.cpp", b.id));
        write_cpp_wrapper(
            &cpp_vec_f32_fast,
            &hdr_vec_f32,
            &cls_vec_f32,
            &format!("faust_{}_cpp_vec_fast_f32", b.id),
            "float",
        );
        cpp_f32_fast.push(cpp_vec_f32_fast);

        // 3. Compile Faust -> Rust (-lang rust -double, both scalar and -vec -vs 32)
        run_faust(
            &faust_path,
            &gen_faust_rs_dir.join(format!("{}_scal.rs", b.id)),
            &["-lang", "rust", "-double", "-cn", "FaustBenchDsp"],
        );
        let faust_emit_rust_vec_ms = run_faust(
            &faust_path,
            &gen_faust_rs_dir.join(format!("{}_vec.rs", b.id)),
            &[
                "-lang",
                "rust",
                "-double",
                "-vec",
                "-vs",
                "32",
                "-cn",
                "FaustBenchDsp",
            ],
        );

        stats_list.push(CompileStats {
            id: b.id.to_string(),
            title: b.title.to_string(),
            category: b.category.to_string(),
            inputs: b.inputs,
            outputs: b.outputs,
            gedk_check_ms,
            gedk_emit_opt_ms,
            gedk_emit_fast_ms,
            faust_emit_cpp_scal_ms,
            faust_emit_cpp_vec_ms,
            faust_emit_rust_vec_ms,
            gedk_opt_passes: detect_gedk_passes(&dsp_opt.rust),
            gedk_fast_passes: detect_gedk_passes(&dsp_fast.rust),
            gedk_opt_sat_idx_calls: count_non_def(&dsp_opt.rust, "gedk_sat_idx(", "fn gedk_sat_idx"),
            gedk_fast_sat_idx_calls: count_non_def(&dsp_fast.rust, "gedk_sat_idx(", "fn gedk_sat_idx"),
            gedk_opt_loc: dsp_opt.rust.lines().count(),
            gedk_fast_loc: dsp_fast.rust.lines().count(),
            faust_cpp_vec_loc: faust_cpp_vec_src.lines().count(),
        });

        // Emit module declarations + extern C bindings
        let id = b.id;
        writeln!(
            registry_rs,
            r#"
#[allow(warnings)]
pub mod gedk_{id}_scal {{
    include!(concat!(env!("OUT_DIR"), "/gedk_gen/{id}_scal.rs"));
}}
#[allow(warnings)]
pub mod gedk_{id}_opt {{
    include!(concat!(env!("OUT_DIR"), "/gedk_gen/{id}_opt.rs"));
}}
#[allow(warnings)]
pub mod gedk_{id}_fast {{
    include!(concat!(env!("OUT_DIR"), "/gedk_gen/{id}_fast.rs"));
}}
#[allow(warnings)]
pub mod faust_rs_{id}_scal {{
    use crate::faust_rust_runtime::*;
    use num_traits::Float;
    include!(concat!(env!("OUT_DIR"), "/faust_rs_gen/{id}_scal.rs"));
}}
#[allow(warnings)]
pub mod faust_rs_{id}_vec {{
    use crate::faust_rust_runtime::*;
    use num_traits::Float;
    include!(concat!(env!("OUT_DIR"), "/faust_rs_gen/{id}_vec.rs"));
}}
unsafe extern "C" {{
    pub fn faust_{id}_cpp_scal_f64_new(sr: i32) -> *mut std::ffi::c_void;
    pub fn faust_{id}_cpp_scal_f64_free(p: *mut std::ffi::c_void);
    pub fn faust_{id}_cpp_scal_f64_clear(p: *mut std::ffi::c_void);
    pub fn faust_{id}_cpp_scal_f64_size() -> usize;
    pub fn faust_{id}_cpp_scal_f64_compute(p: *mut std::ffi::c_void, count: i32, inputs: *const *const f64, outputs: *const *mut f64);

    pub fn faust_{id}_cpp_vec_f64_new(sr: i32) -> *mut std::ffi::c_void;
    pub fn faust_{id}_cpp_vec_f64_free(p: *mut std::ffi::c_void);
    pub fn faust_{id}_cpp_vec_f64_clear(p: *mut std::ffi::c_void);
    pub fn faust_{id}_cpp_vec_f64_size() -> usize;
    pub fn faust_{id}_cpp_vec_f64_compute(p: *mut std::ffi::c_void, count: i32, inputs: *const *const f64, outputs: *const *mut f64);

    pub fn faust_{id}_cpp_scal_fast_f64_new(sr: i32) -> *mut std::ffi::c_void;
    pub fn faust_{id}_cpp_scal_fast_f64_free(p: *mut std::ffi::c_void);
    pub fn faust_{id}_cpp_scal_fast_f64_clear(p: *mut std::ffi::c_void);
    pub fn faust_{id}_cpp_scal_fast_f64_size() -> usize;
    pub fn faust_{id}_cpp_scal_fast_f64_compute(p: *mut std::ffi::c_void, count: i32, inputs: *const *const f64, outputs: *const *mut f64);

    pub fn faust_{id}_cpp_vec_fast_f64_new(sr: i32) -> *mut std::ffi::c_void;
    pub fn faust_{id}_cpp_vec_fast_f64_free(p: *mut std::ffi::c_void);
    pub fn faust_{id}_cpp_vec_fast_f64_clear(p: *mut std::ffi::c_void);
    pub fn faust_{id}_cpp_vec_fast_f64_size() -> usize;
    pub fn faust_{id}_cpp_vec_fast_f64_compute(p: *mut std::ffi::c_void, count: i32, inputs: *const *const f64, outputs: *const *mut f64);

    pub fn faust_{id}_cpp_vec_f32_new(sr: i32) -> *mut std::ffi::c_void;
    pub fn faust_{id}_cpp_vec_f32_free(p: *mut std::ffi::c_void);
    pub fn faust_{id}_cpp_vec_f32_clear(p: *mut std::ffi::c_void);
    pub fn faust_{id}_cpp_vec_f32_size() -> usize;
    pub fn faust_{id}_cpp_vec_f32_compute(p: *mut std::ffi::c_void, count: i32, inputs: *const *const f32, outputs: *const *mut f32);

    pub fn faust_{id}_cpp_scal_fast_f32_new(sr: i32) -> *mut std::ffi::c_void;
    pub fn faust_{id}_cpp_scal_fast_f32_free(p: *mut std::ffi::c_void);
    pub fn faust_{id}_cpp_scal_fast_f32_clear(p: *mut std::ffi::c_void);
    pub fn faust_{id}_cpp_scal_fast_f32_size() -> usize;
    pub fn faust_{id}_cpp_scal_fast_f32_compute(p: *mut std::ffi::c_void, count: i32, inputs: *const *const f32, outputs: *const *mut f32);

    pub fn faust_{id}_cpp_vec_fast_f32_new(sr: i32) -> *mut std::ffi::c_void;
    pub fn faust_{id}_cpp_vec_fast_f32_free(p: *mut std::ffi::c_void);
    pub fn faust_{id}_cpp_vec_fast_f32_clear(p: *mut std::ffi::c_void);
    pub fn faust_{id}_cpp_vec_fast_f32_size() -> usize;
    pub fn faust_{id}_cpp_vec_fast_f32_compute(p: *mut std::ffi::c_void, count: i32, inputs: *const *const f32, outputs: *const *mut f32);
}}
"#
        )
        .unwrap();
    }

    // Build factory function returning all 12 benchmark entries
    writeln!(
        registry_rs,
        r#"
pub fn all_benchmarks() -> Vec<crate::BenchEntry> {{
    vec!["#
    )
    .unwrap();
    for b in BENCHMARKS {
        let id = b.id;
        writeln!(
            registry_rs,
            r#"        crate::BenchEntry {{
            id: "{id}",
            title: "{title}",
            category: "{cat}",
            inputs: {n_in},
            outputs: {n_out},
            gedk_scalar: Box::new(crate::GedkAdapter::new(gedk_{id}_scal::Dsp::new())),
            gedk_opt: Box::new(crate::GedkAdapter::new(gedk_{id}_opt::Dsp::new())),
            gedk_fast: Box::new(crate::GedkAdapter::new(gedk_{id}_fast::Dsp::new())),
            faust_cpp_scal_f64: Box::new(crate::FaustCppF64Adapter::new(
                faust_{id}_cpp_scal_f64_new,
                faust_{id}_cpp_scal_f64_free,
                faust_{id}_cpp_scal_f64_clear,
                faust_{id}_cpp_scal_f64_size,
                faust_{id}_cpp_scal_f64_compute,
            )),
            faust_cpp_vec_f64: Box::new(crate::FaustCppF64Adapter::new(
                faust_{id}_cpp_vec_f64_new,
                faust_{id}_cpp_vec_f64_free,
                faust_{id}_cpp_vec_f64_clear,
                faust_{id}_cpp_vec_f64_size,
                faust_{id}_cpp_vec_f64_compute,
            )),
            faust_cpp_scal_fast_f64: Box::new(crate::FaustCppF64Adapter::new(
                faust_{id}_cpp_scal_fast_f64_new,
                faust_{id}_cpp_scal_fast_f64_free,
                faust_{id}_cpp_scal_fast_f64_clear,
                faust_{id}_cpp_scal_fast_f64_size,
                faust_{id}_cpp_scal_fast_f64_compute,
            )),
            faust_cpp_vec_fast_f64: Box::new(crate::FaustCppF64Adapter::new(
                faust_{id}_cpp_vec_fast_f64_new,
                faust_{id}_cpp_vec_fast_f64_free,
                faust_{id}_cpp_vec_fast_f64_clear,
                faust_{id}_cpp_vec_fast_f64_size,
                faust_{id}_cpp_vec_fast_f64_compute,
            )),
            faust_rust_scal_f64: Box::new(crate::FaustRustF64Adapter::new(faust_rs_{id}_scal::FaustBenchDsp::new())),
            faust_rust_vec_f64: Box::new(crate::FaustRustF64Adapter::new(faust_rs_{id}_vec::FaustBenchDsp::new())),
            faust_cpp_vec_f32: Box::new(crate::FaustCppF32Adapter::new(
                faust_{id}_cpp_vec_f32_new,
                faust_{id}_cpp_vec_f32_free,
                faust_{id}_cpp_vec_f32_clear,
                faust_{id}_cpp_vec_f32_size,
                faust_{id}_cpp_vec_f32_compute,
            )),
            faust_cpp_scal_fast_f32: Box::new(crate::FaustCppF32Adapter::new(
                faust_{id}_cpp_scal_fast_f32_new,
                faust_{id}_cpp_scal_fast_f32_free,
                faust_{id}_cpp_scal_fast_f32_clear,
                faust_{id}_cpp_scal_fast_f32_size,
                faust_{id}_cpp_scal_fast_f32_compute,
            )),
            faust_cpp_vec_fast_f32: Box::new(crate::FaustCppF32Adapter::new(
                faust_{id}_cpp_vec_fast_f32_new,
                faust_{id}_cpp_vec_fast_f32_free,
                faust_{id}_cpp_vec_fast_f32_clear,
                faust_{id}_cpp_vec_fast_f32_size,
                faust_{id}_cpp_vec_fast_f32_compute,
            )),
        }},"#,
            id = id,
            title = b.title,
            cat = b.category,
            n_in = b.inputs,
            n_out = b.outputs,
        )
        .unwrap();
    }
    writeln!(registry_rs, "    ]\n}}").unwrap();

    fs::write(out_dir.join("registry.rs"), registry_rs).unwrap();
    fs::write(
        out_dir.join("compile_stats.json"),
        serde_json::to_string_pretty(&stats_list).unwrap(),
    )
    .unwrap();

    // Compile the 4 C++ static libraries with clang++ -O3
    let compile_cpp_group = |lib_name: &str, files: &[PathBuf], extra_flags: &[&str]| {
        let mut build = cc::Build::new();
        build
            .cpp(true)
            .compiler("clang++")
            .include(&gen_faust_cpp_dir)
            .include("/usr/include")
            .flag("-std=c++17")
            .flag("-O3")
            .flag(cpp_arch_flag)
            .flag("-Wno-unused-parameter")
            .flag("-Wno-unused-variable")
            .flag("-Wno-unused-but-set-variable")
            .flag("-Wno-overloaded-virtual");
        for f in extra_flags {
            build.flag(f);
        }
        for file in files {
            build.file(file);
        }
        build.compile(lib_name);
    };

    compile_cpp_group("faust_cpp_f64_strict", &cpp_f64_strict, &["-fno-math-errno"]);
    compile_cpp_group("faust_cpp_f64_fast", &cpp_f64_fast, &["-ffast-math"]);
    compile_cpp_group("faust_cpp_f32_strict", &cpp_f32_strict, &["-fno-math-errno"]);
    compile_cpp_group("faust_cpp_f32_fast", &cpp_f32_fast, &["-ffast-math"]);
}
