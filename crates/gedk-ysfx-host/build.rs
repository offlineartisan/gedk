use std::fs;
use std::path::PathBuf;

#[path = "src/build_probe.rs"]
mod build_probe;

// Upstream `vendor/ysfx/cmake.ysfx.txt` attaches `ysfx-api` to target `ysfx`,
// which writes `exports/ysfx.txt` and creates `api/` inside the submodule tree.
// Wrap `vendor/ysfx` from `OUT_DIR` and archive its object targets directly so
// builds never dirty `vendor/ysfx`.
const WRAPPER_CMAKELISTS: &str = r#"cmake_minimum_required(VERSION 3.15)
project(ysfx_wrapper LANGUAGES C CXX ASM)

file(TO_CMAKE_PATH "${YSFX_SRC}" YSFX_SRC_DIR)
add_subdirectory("${YSFX_SRC_DIR}" ysfx_build EXCLUDE_FROM_ALL)

add_library(ysfx-archive STATIC)
set_target_properties(ysfx-archive PROPERTIES OUTPUT_NAME "ysfx")
target_link_libraries(ysfx-archive PRIVATE
    ysfx-private
    eel2
    wdl-base)
if(YSFX_GFX)
    target_link_libraries(ysfx-archive PUBLIC lice)
endif()
if(NOT YSFX_PORTABLE AND MSVC AND MSVC_C_ARCHITECTURE_ID STREQUAL "x64")
    set(YSFX_NASM_OBJ "${CMAKE_CURRENT_BINARY_DIR}/asm-nseel-x64-sse.obj")
    add_custom_command(
        OUTPUT "${YSFX_NASM_OBJ}"
        COMMAND "${NASM_PROGRAM}" "-f" "win64" "-o" "${YSFX_NASM_OBJ}" "${YSFX_SRC_DIR}/thirdparty/WDL/source/WDL/eel2/asm-nseel-x64-sse.asm"
        DEPENDS "${YSFX_SRC_DIR}/thirdparty/WDL/source/WDL/eel2/asm-nseel-x64-sse.asm")
    target_sources(ysfx-archive PRIVATE "${YSFX_NASM_OBJ}")
endif()
"#;

fn main() {
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../vendor/ysfx");
    if let Err(err) = build_probe::validate_ysfx_submodule(&root) {
        panic!("{err}");
    }
    println!(
        "cargo:rerun-if-changed={}",
        root.join(build_probe::YSFX_HEADER_REL).display()
    );
    println!(
        "cargo:rerun-if-changed={}",
        root.join(build_probe::DR_WAV_HEADER_REL).display()
    );
    println!("cargo:rerun-if-env-changed=NASM_PROGRAM");

    if cfg!(windows) {
        let host = std::env::var("HOST").unwrap_or_default();
        let target = std::env::var("TARGET").unwrap_or_default();
        for key in build_probe::cmake_env_keys(&host, &target) {
            println!("cargo:rerun-if-env-changed={key}");
        }
        if let Some(cmake_exe) = build_probe::discover_windows_cmake(&host, &target) {
            // SAFETY: `build.rs` runs single-threaded before invoking CMake; setting
            // `CMAKE` here lets the `cmake` crate pick up Visual Studio's bundled `cmake.exe`.
            unsafe {
                std::env::set_var("CMAKE", &cmake_exe);
            }
        }
    }

    let out_dir = PathBuf::from(std::env::var_os("OUT_DIR").expect("OUT_DIR not set"));
    let wrapper_dir = out_dir.join("ysfx-cmake");
    fs::create_dir_all(&wrapper_dir).expect("create ysfx-cmake wrapper dir");
    let wrapper_cmakelists = wrapper_dir.join("CMakeLists.txt");
    if fs::read_to_string(&wrapper_cmakelists).ok().as_deref() != Some(WRAPPER_CMAKELISTS) {
        fs::write(&wrapper_cmakelists, WRAPPER_CMAKELISTS).expect("write wrapper CMakeLists.txt");
    }

    let mut config = cmake::Config::new(&wrapper_dir);
    let target_os = std::env::var("CARGO_CFG_TARGET_OS").unwrap_or_default();
    let target_env = std::env::var("CARGO_CFG_TARGET_ENV").unwrap_or_default();
    let target_arch = std::env::var("CARGO_CFG_TARGET_ARCH").unwrap_or_default();
    let nasm_program = std::env::var_os("NASM_PROGRAM");
    let path_dirs: Vec<PathBuf> = std::env::var_os("PATH")
        .map(|value| std::env::split_paths(&value).collect())
        .unwrap_or_default();
    match build_probe::decide_nasm(
        &target_os,
        &target_env,
        &target_arch,
        nasm_program.as_deref(),
        &path_dirs,
    ) {
        build_probe::NasmDecision::NotApplicable => {}
        build_probe::NasmDecision::NativeAssembly(path) => {
            config
                .define("YSFX_PORTABLE", "OFF")
                .define("NASM_PROGRAM", path);
        }
        build_probe::NasmDecision::PortableFallback => {
            config.define("YSFX_PORTABLE", "ON");
        }
    }
    // EEL2's `time_precise` reads the clock through `gettimeofday`. The host
    // routes that call through `ysfx_host_gettimeofday`, which can freeze the
    // clock so that two renders of an effect draw the same frames.
    if target_os != "windows" {
        config
            .cflag("-Dgettimeofday=ysfx_host_gettimeofday")
            .cxxflag("-Dgettimeofday=ysfx_host_gettimeofday");
    }
    let dst = config
        .define("YSFX_SRC", &root)
        .define("YSFX_PLUGIN", "OFF")
        .define("YSFX_GFX", "ON")
        .define("YSFX_TESTS", "OFF")
        .define("YSFX_TOOLS", "OFF")
        // `cmake.wdl.txt` resolves its upstream GAS checksum against `CMAKE_SOURCE_DIR`.
        .define("YSFX_SKIP_CHECKSUM", "ON")
        .profile("Release")
        .build_target("ysfx-archive")
        .build();

    println!(
        "cargo:rustc-link-search=native={}",
        dst.join("build").display()
    );
    // Multi-config generators (Visual Studio on Windows) place Release archives in build/Release.
    let release_dir = dst.join("build").join("Release");
    if release_dir.is_dir() {
        println!("cargo:rustc-link-search=native={}", release_dir.display());
    }
    // ysfx builds with hidden visibility. The archive index on macOS leaves out
    // hidden symbols, so the linker cannot find the SWELL classes in a normal
    // link. A whole-archive link includes every object file.
    println!("cargo:rustc-link-lib=static:+whole-archive=ysfx");
    match std::env::var("CARGO_CFG_TARGET_OS").as_deref() {
        Ok("macos") | Ok("ios") => {
            println!("cargo:rustc-link-lib=c++");
            for framework in ["Cocoa", "Carbon", "Foundation", "Metal", "QuartzCore"] {
                println!("cargo:rustc-link-lib=framework={framework}");
            }
        }
        Ok("windows") => {
            for lib in ["gdi32", "user32", "advapi32", "comdlg32", "shell32"] {
                println!("cargo:rustc-link-lib={lib}");
            }
        }
        _ => {
            println!("cargo:rustc-link-lib=stdc++");
            if let Ok(cache) = fs::read_to_string(dst.join("build").join("CMakeCache.txt")) {
                if cache.lines().any(|l| {
                    l.starts_with("FREETYPE_LIBRARY_RELEASE:FILEPATH=") && !l.ends_with("-NOTFOUND")
                }) {
                    println!("cargo:rustc-link-lib=freetype");
                }
                if cache.lines().any(|l| {
                    l.starts_with("Fontconfig_LIBRARY:FILEPATH=") && !l.ends_with("-NOTFOUND")
                }) {
                    println!("cargo:rustc-link-lib=fontconfig");
                }
            }
        }
    }
}
