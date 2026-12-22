//! Records build metadata (git commit, source directory, rustc version, and hot-reload rpath).

use std::env;
use std::path::Path;

fn main() {
    let root = env::var("CARGO_MANIFEST_DIR").unwrap();
    embed_build_commit(&root);
    embed_hot_reload_metadata();
}

fn embed_hot_reload_metadata() {
    let profile = env::var("PROFILE").unwrap_or_else(|_| "debug".to_string());
    println!("cargo:rustc-env=GEDK_BUILD_PROFILE={profile}");

    let rustc = env::var("RUSTC").unwrap_or_else(|_| "rustc".to_string());
    let rustc_ver = std::process::Command::new(&rustc)
        .arg("--version")
        .output()
        .ok()
        .filter(|o| o.status.success())
        .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
        .unwrap_or_default();
    println!("cargo:rustc-env=GEDK_RUSTC_VERSION={rustc_ver}");

    let target_os = env::var("CARGO_CFG_TARGET_OS").unwrap_or_default();
    let target_arch = env::var("CARGO_CFG_TARGET_ARCH").unwrap_or_default();
    if target_arch != "wasm32" && env::var_os("CARGO_FEATURE_HOT_RELOAD").is_some() {
        if target_os == "linux" {
            println!("cargo:rustc-link-arg=-Wl,-rpath,$ORIGIN");
            println!("cargo:rustc-link-arg=-Wl,-rpath,$ORIGIN/deps");
            if let Ok(out) = std::process::Command::new(&rustc)
                .args(["--print", "target-libdir"])
                .output()
            {
                if out.status.success() {
                    let libdir = String::from_utf8_lossy(&out.stdout).trim().to_string();
                    if !libdir.is_empty() {
                        println!("cargo:rustc-link-arg=-Wl,-rpath,{libdir}");
                    }
                }
            }
        } else if target_os == "macos" {
            println!("cargo:rustc-link-arg=-Wl,-rpath,@loader_path");
            println!("cargo:rustc-link-arg=-Wl,-rpath,@loader_path/deps");
        }
    }
}

/// Records the commit this binary was built from, so the update checker can tell whether the
/// remote main branch holds commits the running build lacks.
fn embed_build_commit(root: &str) {
    let git = |args: &[&str]| {
        std::process::Command::new("git")
            .arg("-C")
            .arg(root)
            .args(args)
            .output()
            .ok()
            .filter(|o| o.status.success())
            .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
            .filter(|s| !s.is_empty())
    };
    let sha = git(&["rev-parse", "HEAD"]).unwrap_or_default();
    println!("cargo:rustc-env=GEDK_APP_BUILD_SHA={sha}");
    println!("cargo:rustc-env=GEDK_APP_SOURCE_DIR={root}");
    // Rebuild when HEAD moves: HEAD itself, the branch it points at, and packed refs.
    let mut watched = vec!["HEAD".to_string(), "packed-refs".to_string()];
    if let Some(branch) = git(&["symbolic-ref", "-q", "HEAD"]) {
        watched.push(branch);
    }
    for name in watched {
        // A path that does not exist would make cargo rerun this script on every build.
        if let Some(path) = git(&["rev-parse", "--path-format=absolute", "--git-path", &name])
            .filter(|p| Path::new(p).exists())
        {
            println!("cargo:rerun-if-changed={path}");
        }
    }
}
