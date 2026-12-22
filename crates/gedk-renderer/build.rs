use std::env;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

fn main() {
    println!("cargo:rerun-if-env-changed=GEDK_RENDERER_LIB_DIR");

    // When the `gpu` feature is disabled (e.g. pure-Rust software/Nerves builds), skip all C
    // compilation and native staticlib linking completely.
    if env::var_os("CARGO_FEATURE_GPU").is_none() {
        return;
    }

    let manifest_dir = PathBuf::from(
        env::var_os("CARGO_MANIFEST_DIR").expect("CARGO_MANIFEST_DIR must be set by Cargo"),
    );

    if let Some(prebuilt_dir) = resolve_prebuilt_lib_dir() {
        println!("cargo:rustc-link-search=native={}", prebuilt_dir.display());
        println!("cargo:rustc-link-lib=static=okit_pull_scene");
        return;
    }

    let src = manifest_dir.join("csrc").join("pull_scene.c");
    if !src.is_file() {
        panic!(
            "gedk-renderer: neither `GEDK_RENDERER_LIB_DIR` nor `{}` is present; set `GEDK_RENDERER_LIB_DIR` to the directory containing the prebuilt `libokit_pull_scene.a` / `okit_pull_scene.lib`, or disable the `gpu` feature.",
            src.display()
        );
    }

    build_c11_pull_renderer(&manifest_dir);
}

fn resolve_prebuilt_lib_dir() -> Option<PathBuf> {
    let dir = env::var_os("GEDK_RENDERER_LIB_DIR").filter(|v| !v.is_empty())?;
    let path = PathBuf::from(dir);
    let target_env = env::var("CARGO_CFG_TARGET_ENV").unwrap_or_default();
    let lib_name = if target_env == "msvc" {
        "okit_pull_scene.lib"
    } else {
        "libokit_pull_scene.a"
    };
    let lib_file = path.join(lib_name);
    assert!(
        lib_file.is_file(),
        "GEDK_RENDERER_LIB_DIR is set to `{}`, but `{}` was not found",
        path.display(),
        lib_file.display()
    );
    println!("cargo:rerun-if-changed={}", lib_file.display());
    Some(path)
}

fn build_c11_pull_renderer(manifest_dir: &Path) {
    println!("cargo:rerun-if-changed=csrc/pull_scene.c");
    println!("cargo:rerun-if-changed=csrc/pull_scene.h");

    let out_dir = PathBuf::from(env::var("OUT_DIR").expect("OUT_DIR"));
    let src = manifest_dir.join("csrc").join("pull_scene.c");

    let target = env::var("TARGET").expect("TARGET");
    let host = env::var("HOST").expect("HOST");
    let target_os = env::var("CARGO_CFG_TARGET_OS").unwrap_or_default();
    let target_env = env::var("CARGO_CFG_TARGET_ENV").unwrap_or_default();
    let opt_level = env::var("OPT_LEVEL").unwrap_or_else(|_| "2".to_string());

    let is_msvc = target_env == "msvc";
    let is_cross = target != host;
    let obj_path = out_dir.join(if is_msvc {
        "pull_scene.obj"
    } else {
        "pull_scene.o"
    });
    let lib_path = out_dir.join(if is_msvc {
        "okit_pull_scene.lib"
    } else {
        "libokit_pull_scene.a"
    });

    let target_env_key = format!("CC_{}", target.replace('-', "_"));
    let cc = env::var(&target_env_key).unwrap_or_else(|_| {
        if is_msvc && !is_cross {
            env::var("CC").unwrap_or_else(|_| {
                if Command::new("cl.exe").arg("/?").output().is_ok() {
                    "cl.exe".to_string()
                } else if Command::new("clang-cl").arg("/?").output().is_ok() {
                    "clang-cl".to_string()
                } else {
                    "clang".to_string()
                }
            })
        } else if is_cross {
            "clang".to_string()
        } else {
            env::var("CC").unwrap_or_else(|_| "cc".to_string())
        }
    });

    let cc_stem = Path::new(&cc)
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    let is_cl_like = cc_stem == "cl" || cc_stem == "clang-cl";

    if is_cl_like {
        let opt_flag = if opt_level == "0" { "/Od" } else { "/O2" };
        let mut cmd = Command::new(&cc);
        if is_cross && cc_stem == "clang-cl" {
            cmd.arg(format!("--target={target}"));
        }
        cmd.args(["/nologo", "/std:c11", opt_flag, "/W4", "/WX", "/c"]);
        if cc_stem == "clang-cl" {
            cmd.args(["/clang:-ffreestanding", "/clang:-fno-builtin"]);
        }
        cmd.arg(&src).arg(format!("/Fo:{}", obj_path.display()));
        let status = cmd
            .status()
            .unwrap_or_else(|e| panic!("failed to invoke C compiler `{cc}`: {e}"));
        assert!(
            status.success(),
            "`{cc}` failed compiling {} for target `{target}`",
            src.display()
        );

        let _ = fs::remove_file(&lib_path);
        if Command::new("lib.exe").arg("/?").output().is_ok() {
            let status = Command::new("lib.exe")
                .arg("/nologo")
                .arg(format!("/OUT:{}", lib_path.display()))
                .arg(&obj_path)
                .status()
                .expect("failed to invoke lib.exe");
            assert!(status.success(), "lib.exe failed archiving okit_pull_scene");
        } else if Command::new("llvm-lib").arg("--version").output().is_ok() {
            let status = Command::new("llvm-lib")
                .arg("/nologo")
                .arg(format!("/OUT:{}", lib_path.display()))
                .arg(&obj_path)
                .status()
                .expect("failed to invoke llvm-lib");
            assert!(
                status.success(),
                "llvm-lib failed archiving okit_pull_scene"
            );
        } else {
            let ar = env::var("AR").unwrap_or_else(|_| {
                if Command::new("llvm-ar").arg("--version").output().is_ok() {
                    "llvm-ar".to_string()
                } else {
                    "ar".to_string()
                }
            });
            let status = Command::new(&ar)
                .args(["rcs"])
                .arg(&lib_path)
                .arg(&obj_path)
                .status()
                .unwrap_or_else(|e| panic!("failed to invoke archiver `{ar}`: {e}"));
            assert!(
                status.success(),
                "`{ar}` failed archiving {}",
                lib_path.display()
            );
        }
    } else {
        compile_clang_or_gcc(
            &cc,
            &target,
            is_cross,
            &target_os,
            &opt_level,
            &src,
            &obj_path,
            &lib_path,
            is_msvc || is_cross,
        );
    }

    println!("cargo:rustc-link-search=native={}", out_dir.display());
    println!("cargo:rustc-link-lib=static=okit_pull_scene");
}

fn clang_target_triple(rust_target: &str) -> &str {
    match rust_target {
        "aarch64-apple-ios-sim" => "arm64-apple-ios14.0-simulator",
        "aarch64-apple-ios" => "arm64-apple-ios14.0",
        "x86_64-apple-ios" => "x86_64-apple-ios14.0-simulator",
        other => other,
    }
}

fn ios_sdk_name(rust_target: &str) -> Option<&'static str> {
    match rust_target {
        "aarch64-apple-ios-sim" | "x86_64-apple-ios" => Some("iphonesimulator"),
        "aarch64-apple-ios" => Some("iphoneos"),
        _ => None,
    }
}

fn resolve_apple_sdk_path(sdk_name: &str) -> Option<String> {
    let out = Command::new("xcrun")
        .args(["--sdk", sdk_name, "--show-sdk-path"])
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    let path = String::from_utf8(out.stdout).ok()?.trim().to_string();
    (!path.is_empty()).then_some(path)
}

#[allow(clippy::too_many_arguments)]
fn compile_clang_or_gcc(
    cc: &str,
    target: &str,
    is_cross: bool,
    target_os: &str,
    opt_level: &str,
    src: &Path,
    obj_path: &Path,
    lib_path: &Path,
    prefer_llvm_ar: bool,
) {
    let mut cmd = Command::new(cc);
    if is_cross {
        cmd.arg(format!("--target={}", clang_target_triple(target)));
        if let Some(sdk_name) = ios_sdk_name(target)
            && let Some(sdk_path) = resolve_apple_sdk_path(sdk_name)
        {
            cmd.arg("-isysroot").arg(sdk_path);
        }
    }
    let opt_flag = match opt_level {
        "0" => "-O0",
        "1" => "-O1",
        "s" | "z" => "-Os",
        _ => "-O3",
    };
    cmd.args([
        "-std=c11",
        opt_flag,
        "-ffreestanding",
        "-fno-builtin",
        "-Wall",
        "-Wextra",
        "-Werror",
        "-pedantic",
    ]);
    if target_os != "windows" {
        cmd.arg("-fPIC");
    }
    cmd.arg("-c").arg(src).arg("-o").arg(obj_path);

    let status = cmd
        .status()
        .unwrap_or_else(|e| panic!("failed to invoke C compiler `{cc}`: {e}"));
    assert!(
        status.success(),
        "`{cc}` failed compiling {} for target `{target}`",
        src.display()
    );

    let ar = if prefer_llvm_ar {
        env::var("AR").unwrap_or_else(|_| {
            if Command::new("llvm-ar").arg("--version").output().is_ok() {
                "llvm-ar".to_string()
            } else {
                "ar".to_string()
            }
        })
    } else {
        env::var("AR").unwrap_or_else(|_| "ar".to_string())
    };
    let _ = fs::remove_file(lib_path);
    let status = Command::new(&ar)
        .args(["rcs"])
        .arg(lib_path)
        .arg(obj_path)
        .status()
        .unwrap_or_else(|e| panic!("failed to invoke archiver `{ar}`: {e}"));
    assert!(
        status.success(),
        "`{ar}` failed archiving {}",
        lib_path.display()
    );
}
