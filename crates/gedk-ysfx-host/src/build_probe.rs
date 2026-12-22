use std::ffi::{OsStr, OsString};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

pub const YSFX_HEADER_REL: &str = "include/ysfx.h";
pub const DR_WAV_HEADER_REL: &str = "thirdparty/dr_libs/dr_wav.h";

const VS_CMAKE_COMPONENTS: &[&str] = &[
    "Common7",
    "IDE",
    "CommonExtensions",
    "Microsoft",
    "CMake",
    "CMake",
    "bin",
    "cmake.exe",
];

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NasmDecision {
    NotApplicable,
    NativeAssembly(PathBuf),
    PortableFallback,
}

/// Validates that `vendor/ysfx` and its required nested `dr_libs` submodule are present.
pub fn validate_ysfx_submodule(root: &Path) -> Result<(), String> {
    if !root.join("CMakeLists.txt").is_file() {
        return Err(
            "vendor/ysfx is missing (CMakeLists.txt not found). Run `git submodule update --init --recursive`."
                .to_string(),
        );
    }
    if !root.join(DR_WAV_HEADER_REL).is_file() {
        return Err(format!(
            "vendor/ysfx nested submodule dr_libs is missing ({DR_WAV_HEADER_REL} not found). Run `git submodule update --init --recursive`."
        ));
    }
    Ok(())
}

fn resolve_absolute(path: PathBuf) -> PathBuf {
    std::path::absolute(&path).unwrap_or(path)
}

/// Chooses between native x64 assembly and portable mode for Windows MSVC x86_64 builds.
pub fn decide_nasm(
    target_os: &str,
    target_env: &str,
    target_arch: &str,
    nasm_program: Option<&OsStr>,
    path_dirs: &[PathBuf],
) -> NasmDecision {
    if target_os != "windows" || target_env != "msvc" || target_arch != "x86_64" {
        return NasmDecision::NotApplicable;
    }

    if let Some(override_path) = nasm_program.filter(|value| !value.is_empty()) {
        let candidate = PathBuf::from(override_path);
        if candidate.is_file() {
            return NasmDecision::NativeAssembly(resolve_absolute(candidate));
        }
    }

    for dir in path_dirs {
        for name in ["nasm.exe", "nasm"] {
            let candidate = dir.join(name);
            if candidate.is_file() {
                return NasmDecision::NativeAssembly(resolve_absolute(candidate));
            }
        }
    }

    NasmDecision::PortableFallback
}

/// Returns the environment variable keys that the `cmake` crate checks for `CMAKE`, in precedence order.
pub fn cmake_env_keys(host: &str, target: &str) -> [String; 4] {
    let kind = if host == target { "HOST" } else { "TARGET" };
    let target_u = target.replace('-', "_");
    [
        format!("CMAKE_{target}"),
        format!("CMAKE_{target_u}"),
        format!("{kind}_CMAKE"),
        "CMAKE".to_string(),
    ]
}

pub fn find_cmake_in_path(path_dirs: &[PathBuf]) -> Option<PathBuf> {
    for dir in path_dirs {
        let candidate = dir.join("cmake.exe");
        if candidate.is_file() {
            return Some(resolve_absolute(candidate));
        }
    }
    None
}

pub fn find_cmake_in_vs_install_root(install_root: &Path) -> Option<PathBuf> {
    let mut candidate = install_root.to_path_buf();
    for component in VS_CMAKE_COMPONENTS {
        candidate.push(component);
    }
    candidate.is_file().then_some(candidate)
}

pub fn scan_vs_base_dirs(vs_base_dirs: &[PathBuf]) -> Option<PathBuf> {
    for base in vs_base_dirs {
        let Ok(years) = fs::read_dir(base) else {
            continue;
        };
        let mut year_dirs: Vec<PathBuf> = years
            .flatten()
            .map(|entry| entry.path())
            .filter(|path| path.is_dir())
            .collect();
        year_dirs.sort_by(|a, b| b.cmp(a));

        for year_dir in year_dirs {
            let Ok(editions) = fs::read_dir(&year_dir) else {
                continue;
            };
            let mut edition_dirs: Vec<PathBuf> = editions
                .flatten()
                .map(|entry| entry.path())
                .filter(|path| path.is_dir())
                .collect();
            edition_dirs.sort();

            for edition_dir in edition_dirs {
                if let Some(cmake_exe) = find_cmake_in_vs_install_root(&edition_dir) {
                    return Some(cmake_exe);
                }
            }
        }
    }
    None
}

/// Resolves a bundled Visual Studio `cmake.exe` on Windows when no `CMAKE` env key or `PATH` binary exists.
pub fn resolve_windows_cmake<FEnv, FVswhere>(
    host: &str,
    target: &str,
    env_var: FEnv,
    path_dirs: &[PathBuf],
    vswhere_roots: FVswhere,
    vs_base_dirs: &[PathBuf],
) -> Option<PathBuf>
where
    FEnv: Fn(&str) -> Option<OsString>,
    FVswhere: FnOnce() -> Vec<PathBuf>,
{
    for key in cmake_env_keys(host, target) {
        if env_var(&key).is_some_and(|value| !value.is_empty()) {
            return None;
        }
    }

    if find_cmake_in_path(path_dirs).is_some() {
        return None;
    }

    for root in vswhere_roots() {
        if let Some(cmake_exe) = find_cmake_in_vs_install_root(&root) {
            return Some(cmake_exe);
        }
    }

    scan_vs_base_dirs(vs_base_dirs)
}

fn vswhere_install_roots(program_files_x86: Option<&OsStr>) -> Vec<PathBuf> {
    let Some(base) = program_files_x86.filter(|value| !value.is_empty()) else {
        return Vec::new();
    };
    let vswhere = PathBuf::from(base)
        .join("Microsoft Visual Studio")
        .join("Installer")
        .join("vswhere.exe");
    if !vswhere.is_file() {
        return Vec::new();
    }
    let Ok(output) = Command::new(vswhere)
        .args(["-all", "-products", "*", "-property", "installationPath"])
        .output()
    else {
        return Vec::new();
    };
    if !output.status.success() {
        return Vec::new();
    }
    String::from_utf8_lossy(&output.stdout)
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .map(PathBuf::from)
        .collect()
}

/// Probes the Windows host environment for a Visual Studio bundled `cmake.exe` fallback.
#[allow(dead_code)]
pub fn discover_windows_cmake(host: &str, target: &str) -> Option<PathBuf> {
    let path_dirs: Vec<PathBuf> = std::env::var_os("PATH")
        .map(|value| std::env::split_paths(&value).collect())
        .unwrap_or_default();
    let program_files_x86 = std::env::var_os("ProgramFiles(x86)");
    let program_files = std::env::var_os("ProgramFiles");
    let mut vs_base_dirs = Vec::new();
    for root in [&program_files_x86, &program_files].into_iter().flatten() {
        if !root.is_empty() {
            vs_base_dirs.push(PathBuf::from(root).join("Microsoft Visual Studio"));
        }
    }
    resolve_windows_cmake(
        host,
        target,
        |key| std::env::var_os(key),
        &path_dirs,
        || vswhere_install_roots(program_files_x86.as_deref()),
        &vs_base_dirs,
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;
    use tempfile::TempDir;

    fn touch(path: &Path) {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).unwrap();
        }
        fs::write(path, b"").unwrap();
    }

    #[test]
    fn submodule_validation_checks_manifest_and_nested_dr_wav() {
        let dir = TempDir::new().unwrap();
        let root = dir.path();

        let err = validate_ysfx_submodule(root).unwrap_err();
        assert!(err.contains("git submodule update --init --recursive"), "{err}");
        assert!(err.contains("CMakeLists.txt"), "{err}");

        touch(&root.join("CMakeLists.txt"));
        let err = validate_ysfx_submodule(root).unwrap_err();
        assert!(err.contains("git submodule update --init --recursive"), "{err}");
        assert!(err.contains(DR_WAV_HEADER_REL), "{err}");

        touch(&root.join(DR_WAV_HEADER_REL));
        validate_ysfx_submodule(root).unwrap();
        assert_eq!(YSFX_HEADER_REL, "include/ysfx.h");
    }

    #[test]
    fn nasm_probe_uses_portable_fallback_when_absent_on_windows_msvc_x64() {
        let dir = TempDir::new().unwrap();
        let empty_bin = dir.path().join("bin");
        fs::create_dir_all(&empty_bin).unwrap();

        let decision = decide_nasm("windows", "msvc", "x86_64", None, &[empty_bin]);
        assert_eq!(decision, NasmDecision::PortableFallback);
    }

    #[test]
    fn nasm_probe_prefers_existing_override_and_falls_back_to_path_with_absolute_paths() {
        let dir = TempDir::new().unwrap();
        let custom_nasm = dir.path().join("custom").join("nasm.exe");
        let path_bin = dir.path().join("path-bin");
        let path_nasm = path_bin.join("nasm.exe");
        touch(&custom_nasm);
        touch(&path_nasm);

        // Explicit NASM_PROGRAM wins even when PATH is empty.
        let decision = decide_nasm(
            "windows",
            "msvc",
            "x86_64",
            Some(custom_nasm.as_os_str()),
            &[],
        );
        assert_eq!(
            decision,
            NasmDecision::NativeAssembly(resolve_absolute(custom_nasm.clone()))
        );

        // Removing NASM_PROGRAM resolves PATH nasm.exe with an explicit absolute path.
        let decision = decide_nasm(
            "windows",
            "msvc",
            "x86_64",
            None,
            std::slice::from_ref(&path_bin),
        );
        assert_eq!(
            decision,
            NasmDecision::NativeAssembly(resolve_absolute(path_nasm.clone()))
        );

        // Non-existent NASM_PROGRAM falls back to PATH.
        let missing = dir.path().join("does-not-exist").join("nasm.exe");
        let decision = decide_nasm(
            "windows",
            "msvc",
            "x86_64",
            Some(missing.as_os_str()),
            &[path_bin],
        );
        assert_eq!(
            decision,
            NasmDecision::NativeAssembly(resolve_absolute(path_nasm))
        );
    }

    #[test]
    fn nasm_probe_does_not_override_other_targets() {
        for (os, env, arch) in [
            ("macos", "", "aarch64"),
            ("linux", "gnu", "x86_64"),
            ("windows", "gnu", "x86_64"),
            ("windows", "msvc", "aarch64"),
        ] {
            let decision = decide_nasm(os, env, arch, None, &[]);
            assert_eq!(decision, NasmDecision::NotApplicable, "{os}/{env}/{arch}");
        }
    }

    #[test]
    fn windows_cmake_discovery_respects_all_cmake_crate_env_keys() {
        let dir = TempDir::new().unwrap();
        let vs_root = dir.path().join("VS").join("2022").join("BuildTools");
        let vs_cmake = vs_root
            .join("Common7")
            .join("IDE")
            .join("CommonExtensions")
            .join("Microsoft")
            .join("CMake")
            .join("CMake")
            .join("bin")
            .join("cmake.exe");
        touch(&vs_cmake);

        let host = "x86_64-pc-windows-msvc";
        let target_same = "x86_64-pc-windows-msvc";
        for key in [
            "CMAKE_x86_64-pc-windows-msvc",
            "CMAKE_x86_64_pc_windows_msvc",
            "HOST_CMAKE",
            "CMAKE",
        ] {
            let env = HashMap::from([(key.to_string(), OsString::from("C:\\custom\\cmake.exe"))]);
            let found = resolve_windows_cmake(
                host,
                target_same,
                |k| env.get(k).cloned(),
                &[],
                || vec![vs_root.clone()],
                &[dir.path().join("VS")],
            );
            assert_eq!(found, None, "key {key} should suppress probing");
        }

        // Cross-target checks TARGET_CMAKE rather than HOST_CMAKE.
        let target_cross = "aarch64-pc-windows-msvc";
        let env_target = HashMap::from([(
            "TARGET_CMAKE".to_string(),
            OsString::from("C:\\custom\\cmake.exe"),
        )]);
        let found = resolve_windows_cmake(
            host,
            target_cross,
            |k| env_target.get(k).cloned(),
            &[],
            || vec![vs_root.clone()],
            &[dir.path().join("VS")],
        );
        assert_eq!(found, None, "TARGET_CMAKE should suppress probing");

        let env_host_only = HashMap::from([(
            "HOST_CMAKE".to_string(),
            OsString::from("C:\\custom\\cmake.exe"),
        )]);
        let found = resolve_windows_cmake(
            host,
            target_cross,
            |k| env_host_only.get(k).cloned(),
            &[],
            || vec![vs_root],
            &[dir.path().join("VS")],
        );
        assert_eq!(found, Some(vs_cmake));
    }

    #[test]
    fn windows_cmake_discovery_skips_when_on_path_and_finds_vs_fallback() {
        let dir = TempDir::new().unwrap();
        let path_bin = dir.path().join("path-bin");
        let path_cmake = path_bin.join("cmake.exe");
        let vs_base = dir.path().join("Microsoft Visual Studio");
        let vs_root = vs_base.join("2022").join("BuildTools");
        let vs_cmake = vs_root
            .join("Common7")
            .join("IDE")
            .join("CommonExtensions")
            .join("Microsoft")
            .join("CMake")
            .join("CMake")
            .join("bin")
            .join("cmake.exe");
        touch(&vs_cmake);

        let host = "x86_64-pc-windows-msvc";

        // Absent from PATH and vswhere empty -> falls back to scanning standard VS directories.
        let found = resolve_windows_cmake(
            host,
            host,
            |_| None,
            std::slice::from_ref(&path_bin),
            Vec::new,
            std::slice::from_ref(&vs_base),
        );
        assert_eq!(found, Some(vs_cmake.clone()));

        // Present via vswhere -> uses vswhere root without needing base scan.
        let found = resolve_windows_cmake(
            host,
            host,
            |_| None,
            std::slice::from_ref(&path_bin),
            || vec![vs_root],
            &[],
        );
        assert_eq!(found, Some(vs_cmake));

        // Present on PATH -> skips probing.
        touch(&path_cmake);
        let found = resolve_windows_cmake(
            host,
            host,
            |_| None,
            &[path_bin],
            Vec::new,
            &[vs_base],
        );
        assert_eq!(found, None);
    }
}
