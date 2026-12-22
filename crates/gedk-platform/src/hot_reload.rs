//! Process-wide hot-reload primitives and ABI identity verification.
//!
//! These primitives live in `gedk-platform` so that when a host binary and its
//! hot-reloadable modules link through `gedk-platform-dylib`, process-wide counters
//! (`GLOBAL_STAGE_SEQ`, `NEXT_LAZY_IMAGE_SEQ`) and runtime build identity checks have a single
//! canonical instance per process—allowing both `gedk` UI code and application UI code
//! to reload safely in place.

use std::fmt;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

const FNV1A_OFFSET_BASIS: u64 = 0xcbf29ce484222325;
const FNV1A_PRIME: u64 = 0x100000001b3;

/// Deterministic FNV-1a 64-bit hash of `gedk-platform/Cargo.toml` and all `.rs` files
/// under `gedk-platform/src/`.
pub const PLATFORM_SOURCE_HASH: &str = env!("GEDK_PLATFORM_SOURCE_HASH");

/// Build identity of `gedk-platform` combining [`PLATFORM_SOURCE_HASH`], target triple,
/// enabled Cargo features, and `rustc --version`.
pub const PLATFORM_BUILD_ID: &str = env!("GEDK_PLATFORM_BUILD_ID");

/// Trimmed `rustc --version` output used to compile `gedk-platform`.
pub const PLATFORM_RUSTC_VERSION: &str = env!("GEDK_RUSTC_VERSION");

/// Process-wide monotonic counter for staged dynamic library filenames.
///
/// Lives in `gedk-platform` (and therefore once per process inside
/// `gedk-platform-dylib`) so even when an in-process hot reload tears down and recreates
/// the UI controller and its reloader, subsequent reloads NEVER reuse a previously `dlopen`ed path.
static GLOBAL_STAGE_SEQ: AtomicU64 = AtomicU64::new(1);

/// Process-wide monotonic counter for lazy-loaded image IDs.
///
/// Lives in `gedk-platform` so hot-reloading `gedk` never resets image IDs and
/// collides with textures already uploaded to the resident renderer.
static NEXT_LAZY_IMAGE_SEQ: AtomicU64 = AtomicU64::new(1);

/// Allocates the next process-wide lazy-image sequence number.
#[inline(never)]
pub fn next_lazy_image_seq() -> u64 {
    NEXT_LAZY_IMAGE_SEQ.fetch_add(1, Ordering::Relaxed)
}

/// Returns the live host `gedk-platform` build ID.
///
/// Marked `#[inline(never)]` so callers linked against `gedk-platform-dylib` always read
/// the host's loaded dylib build ID instead of inlining their own compile-time constant.
#[inline(never)]
pub fn runtime_platform_build_id() -> &'static str {
    PLATFORM_BUILD_ID
}

/// Returns the live host `gedk-platform` source hash.
///
/// Marked `#[inline(never)]` so callers linked against `gedk-platform-dylib` always read
/// the host's loaded dylib source hash instead of inlining their own compile-time constant.
#[inline(never)]
pub fn runtime_platform_source_hash() -> &'static str {
    PLATFORM_SOURCE_HASH
}

/// Returns the live host `rustc --version` string that built `gedk-platform`.
///
/// Marked `#[inline(never)]` so callers linked against `gedk-platform-dylib` always read
/// the host's loaded dylib compiler version instead of inlining their own compile-time constant.
#[inline(never)]
pub fn runtime_rustc_version() -> &'static str {
    PLATFORM_RUSTC_VERSION
}

fn fnv1a_update(mut hash: u64, bytes: &[u8]) -> u64 {
    for &byte in bytes {
        hash ^= u64::from(byte);
        hash = hash.wrapping_mul(FNV1A_PRIME);
    }
    hash
}

fn collect_rs_files(
    dir: &Path,
    rel_dir: &str,
    files: &mut Vec<(String, PathBuf)>,
) -> Result<(), String> {
    let entries_iter = fs::read_dir(dir)
        .map_err(|err| format!("Failed to read directory {}: {err}", dir.display()))?;
    let mut entries = Vec::new();
    for entry in entries_iter {
        entries.push(
            entry.map_err(|err| format!("Failed to read entry in {}: {err}", dir.display()))?,
        );
    }
    entries.sort_by_key(|entry| entry.file_name());

    for entry in entries {
        let path = entry.path();
        let name = entry.file_name();
        let name = name.to_string_lossy();
        let rel_path = format!("{rel_dir}/{name}");
        if path.is_dir() {
            collect_rs_files(&path, &rel_path, files)?;
        } else if path.is_file() && path.extension().and_then(|e| e.to_str()) == Some("rs") {
            files.push((rel_path, path));
        }
    }
    Ok(())
}

/// Computes the deterministic FNV-1a 64-bit hex hash of `Cargo.toml` and all `.rs` files
/// recursively under `src/` in `platform_crate_dir`.
///
/// Uses the exact same algorithm as `gedk-platform/build.rs`, so runtime code can compare
/// the result against [`runtime_platform_source_hash`] to verify whether a checkout's platform
/// sources match the currently running binary.
pub fn hash_platform_source_dir(platform_crate_dir: &Path) -> Result<String, String> {
    let cargo_toml = platform_crate_dir.join("Cargo.toml");
    if !cargo_toml.is_file() {
        return Err(format!(
            "Missing Cargo.toml in platform crate directory {}",
            platform_crate_dir.display()
        ));
    }
    let src_dir = platform_crate_dir.join("src");
    if !src_dir.is_dir() {
        return Err(format!(
            "Missing src/ directory in platform crate directory {}",
            platform_crate_dir.display()
        ));
    }

    let mut files = vec![("Cargo.toml".to_string(), cargo_toml)];
    collect_rs_files(&src_dir, "src", &mut files)?;
    files.sort_by(|a, b| a.0.cmp(&b.0));

    let mut hash = FNV1A_OFFSET_BASIS;
    for (rel_path, full_path) in &files {
        let bytes = fs::read(full_path)
            .map_err(|err| format!("Failed to read {}: {err}", full_path.display()))?;
        hash = fnv1a_update(hash, rel_path.as_bytes());
        hash = fnv1a_update(hash, &[0]);
        hash = fnv1a_update(hash, &(bytes.len() as u64).to_le_bytes());
        hash = fnv1a_update(hash, &bytes);
        hash = fnv1a_update(hash, &[0xff]);
    }
    Ok(format!("{hash:016x}"))
}

/// Reason a hot-reloadable module cannot be safely loaded into the running host process.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HotModuleAbiError {
    AbiVersionMismatch { expected: u32, actual: u32 },
    RustcVersionMismatch { expected: String, actual: String },
    PlatformBuildIdMismatch { expected: String, actual: String },
}

impl fmt::Display for HotModuleAbiError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::AbiVersionMismatch { expected, actual } => write!(
                f,
                "Hot module ABI version mismatch: host expects {expected}, module reports {actual}"
            ),
            Self::RustcVersionMismatch { expected, actual } => write!(
                f,
                "Hot module rustc version mismatch: host uses '{expected}', module was built with '{actual}'"
            ),
            Self::PlatformBuildIdMismatch { expected, actual } => write!(
                f,
                "Hot module gedk-platform build ID mismatch: host has '{expected}', module was built against '{actual}'"
            ),
        }
    }
}

impl std::error::Error for HotModuleAbiError {}

/// Verifies that a freshly loaded hot module's ABI version, `rustc` version, and
/// `gedk-platform` build ID match the live host process.
pub fn verify_hot_module_abi(
    expected_abi: u32,
    actual_abi: u32,
    module_rustc_version: &str,
    module_platform_build_id: &str,
) -> Result<(), HotModuleAbiError> {
    if actual_abi != expected_abi {
        return Err(HotModuleAbiError::AbiVersionMismatch {
            expected: expected_abi,
            actual: actual_abi,
        });
    }
    let expected_rustc = runtime_rustc_version();
    if module_rustc_version != expected_rustc {
        return Err(HotModuleAbiError::RustcVersionMismatch {
            expected: expected_rustc.to_string(),
            actual: module_rustc_version.to_string(),
        });
    }
    let expected_build_id = runtime_platform_build_id();
    if module_platform_build_id != expected_build_id {
        return Err(HotModuleAbiError::PlatformBuildIdMismatch {
            expected: expected_build_id.to_string(),
            actual: module_platform_build_id.to_string(),
        });
    }
    Ok(())
}

/// Tracks whether dead staged libraries from exited host processes have already been scheduled
/// for cleanup in this process.
static PRUNED_DEAD_LIBRARIES_ONCE: AtomicBool = AtomicBool::new(false);

/// Allocates a unique `(tmp_path, final_path)` pair in `stage_dir` for a dynamic library named
/// like `src_name_hint` without copying any bytes.
///
/// Direct `rustc` fast-path builds can link straight to `tmp_path` and atomically rename it to
/// `final_path`, avoiding a full multi-megabyte file copy on every hot reload while preserving
/// process-wide filename uniqueness via `GLOBAL_STAGE_SEQ`.
pub fn allocate_staged_library_paths(
    src_name_hint: &Path,
    stage_dir: &Path,
    seq: u64,
) -> Result<(PathBuf, PathBuf), String> {
    fs::create_dir_all(stage_dir).map_err(|err| {
        format!(
            "Failed to create hot-reload staging dir {}: {err}",
            stage_dir.display()
        )
    })?;
    let stem = src_name_hint
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("module");
    let ext = src_name_hint
        .extension()
        .and_then(|s| s.to_str())
        .unwrap_or(if cfg!(target_os = "macos") {
            "dylib"
        } else if cfg!(windows) {
            "dll"
        } else {
            "so"
        });
    let pid = std::process::id();
    let global_seq = GLOBAL_STAGE_SEQ.fetch_add(1, Ordering::Relaxed);
    if PRUNED_DEAD_LIBRARIES_ONCE
        .compare_exchange(false, true, Ordering::Relaxed, Ordering::Relaxed)
        .is_ok()
    {
        let dir = stage_dir.to_path_buf();
        let stem_owned = stem.to_string();
        let ext_owned = ext.to_string();
        let _ = std::thread::Builder::new()
            .name("gedk-stage-prune".to_string())
            .spawn(move || {
                prune_dead_staged_libraries(&dir, &stem_owned, &ext_owned, pid);
            });
    }
    let dst = stage_dir.join(format!("{stem}.{pid}-{global_seq}-{seq}.{ext}"));
    let tmp = stage_dir.join(format!(".{stem}.{pid}-{global_seq}-{seq}.tmp"));
    Ok((tmp, dst))
}

/// Copies (or CoW-reflinks when supported by the filesystem) a freshly compiled dynamic library to
/// a unique staged path in `stage_dir` so the OS dynamic loader opens the newly built image
/// instead of reusing a cached handle by filename.
pub fn stage_library(src: &Path, stage_dir: &Path, seq: u64) -> Result<PathBuf, String> {
    if !src.is_file() {
        return Err(format!(
            "Hot-reload library was not produced at {}",
            src.display()
        ));
    }
    let (tmp, dst) = allocate_staged_library_paths(src, stage_dir, seq)?;
    copy_or_reflink(src, &tmp).map_err(|err| {
        let _ = fs::remove_file(&tmp);
        format!(
            "Failed to stage {} to {}: {err}",
            src.display(),
            dst.display()
        )
    })?;
    fs::rename(&tmp, &dst).map_err(|err| {
        let _ = fs::remove_file(&tmp);
        format!("Failed to finalize staged library {}: {err}", dst.display())
    })?;
    Ok(dst)
}

/// Attempts an instant copy-on-write clone (`FICLONE` on Linux Btrfs/XFS) so staging multi-MiB
/// shared libraries copies zero data blocks while still creating an independent inode safe from
/// future linker overwrites. Falls back cleanly to `fs::copy` on other filesystems and platforms.
fn copy_or_reflink(src: &Path, dst: &Path) -> std::io::Result<()> {
    #[cfg(target_os = "linux")]
    {
        use std::ffi::{c_int, c_ulong};
        use std::os::fd::AsRawFd;

        // Linux `FICLONE` ioctl (`_IOW(0x94, 9, int)`): identical numeric value across Linux arches.
        const FICLONE: c_ulong = 0x4004_9409;

        unsafe extern "C" {
            fn ioctl(fd: c_int, request: c_ulong, ...) -> c_int;
        }

        if let (Ok(src_file), Ok(dst_file)) = (
            fs::File::open(src),
            fs::OpenOptions::new()
                .write(true)
                .create(true)
                .truncate(true)
                .open(dst),
        ) {
            // Safety: both file descriptors are valid open files owned by `src_file`/`dst_file`
            // for the duration of this syscall, and `FICLONE` takes a single `c_int` source fd.
            let rc = unsafe { ioctl(dst_file.as_raw_fd(), FICLONE, src_file.as_raw_fd()) };
            if rc == 0 {
                if let Ok(meta) = src_file.metadata() {
                    let _ = dst_file.set_permissions(meta.permissions());
                }
                return Ok(());
            }
        }
    }
    fs::copy(src, dst).map(|_| ())
}

/// Best-effort removal of staged dynamic libraries left behind by exited host processes.
fn prune_dead_staged_libraries(stage_dir: &Path, stem: &str, ext: &str, current_pid: u32) {
    #[cfg(target_os = "linux")]
    {
        let prefix = format!("{stem}.");
        let suffix = format!(".{ext}");
        let Ok(entries) = fs::read_dir(stage_dir) else {
            return;
        };
        for entry in entries.flatten() {
            let name = entry.file_name();
            let Some(name_str) = name.to_str() else {
                continue;
            };
            let Some(rest) = name_str
                .strip_prefix(&prefix)
                .and_then(|s| s.strip_suffix(&suffix))
            else {
                continue;
            };
            let Some((pid_str, _)) = rest.split_once('-') else {
                continue;
            };
            let Ok(owner_pid) = pid_str.parse::<u32>() else {
                continue;
            };
            if owner_pid != current_pid && !Path::new(&format!("/proc/{owner_pid}")).exists() {
                let _ = fs::remove_file(entry.path());
            }
        }
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = (stage_dir, stem, ext, current_pid);
    }
}

/// Pure-Rust dynamic library handle for loading hot-reloaded UI modules without extra crates.
///
/// Libraries loaded for in-process Rust hot reload are intentionally kept mapped (`keep_loaded`
/// by default on drop) unless explicitly closed, avoiding thread-local destructor hazards when
/// swapping Rust modules live.
pub struct HotLibrary {
    handle: *mut std::ffi::c_void,
    path: PathBuf,
    close_on_drop: bool,
}

impl HotLibrary {
    /// Opens a dynamic library at `path` (`RTLD_NOW | RTLD_LOCAL` on Unix; `LoadLibraryW` on Windows).
    ///
    /// # Safety
    /// Loading a shared library runs its platform constructors and assumes `path` is a trusted
    /// module built for this host process.
    pub unsafe fn open(path: &Path) -> Result<Self, String> {
        #[cfg(unix)]
        {
            use std::ffi::{CStr, CString, c_char, c_int, c_void};
            use std::os::unix::ffi::OsStrExt;
            const RTLD_NOW: c_int = 2;
            const RTLD_LOCAL: c_int = 0;

            unsafe extern "C" {
                fn dlopen(filename: *const c_char, flags: c_int) -> *mut c_void;
                fn dlerror() -> *const c_char;
            }

            let c_path = CString::new(path.as_os_str().as_bytes())
                .map_err(|_| format!("Library path contains NUL byte: {}", path.display()))?;
            let handle = unsafe { dlopen(c_path.as_ptr(), RTLD_NOW | RTLD_LOCAL) };
            if handle.is_null() {
                let err_ptr = unsafe { dlerror() };
                let detail = if err_ptr.is_null() {
                    "unknown dlopen error".to_string()
                } else {
                    unsafe { CStr::from_ptr(err_ptr) }
                        .to_string_lossy()
                        .into_owned()
                };
                return Err(format!("Failed to load {}: {detail}", path.display()));
            }
            Ok(Self {
                handle,
                path: path.to_path_buf(),
                close_on_drop: false,
            })
        }
        #[cfg(windows)]
        {
            use std::ffi::c_void;
            use std::os::windows::ffi::OsStrExt;

            unsafe extern "system" {
                fn LoadLibraryW(lp_lib_file_name: *const u16) -> *mut c_void;
            }

            let mut wide: Vec<u16> = path.as_os_str().encode_wide().collect();
            wide.push(0);
            let handle = unsafe { LoadLibraryW(wide.as_ptr()) };
            if handle.is_null() {
                return Err(format!(
                    "Failed to load {} (Win32 error {})",
                    path.display(),
                    std::io::Error::last_os_error()
                ));
            }
            Ok(Self {
                handle,
                path: path.to_path_buf(),
                close_on_drop: false,
            })
        }
        #[cfg(not(any(unix, windows)))]
        {
            Err(format!(
                "Dynamic hot reload is unsupported on this platform ({})",
                path.display()
            ))
        }
    }

    /// Resolves a symbol by NUL-terminated ASCII name.
    ///
    /// # Safety
    /// The caller must ensure `T` matches the actual symbol's ABI/type signature in the library.
    pub unsafe fn symbol<T: Copy>(&self, name: &std::ffi::CStr) -> Result<T, String> {
        #[cfg(unix)]
        {
            use std::ffi::{c_char, c_void};

            unsafe extern "C" {
                fn dlsym(handle: *mut c_void, symbol: *const c_char) -> *mut c_void;
            }

            let ptr = unsafe { dlsym(self.handle, name.as_ptr()) };
            if ptr.is_null() {
                return Err(format!(
                    "Missing symbol {} in {}",
                    name.to_string_lossy(),
                    self.path.display()
                ));
            }
            Ok(unsafe { std::mem::transmute_copy::<*mut c_void, T>(&ptr) })
        }
        #[cfg(windows)]
        {
            use std::ffi::{c_char, c_void};

            unsafe extern "system" {
                fn GetProcAddress(
                    h_module: *mut c_void,
                    lp_proc_name: *const c_char,
                ) -> *mut c_void;
            }

            let ptr = unsafe { GetProcAddress(self.handle, name.as_ptr()) };
            if ptr.is_null() {
                return Err(format!(
                    "Missing symbol {} in {}",
                    name.to_string_lossy(),
                    self.path.display()
                ));
            }
            Ok(unsafe { std::mem::transmute_copy::<*mut c_void, T>(&ptr) })
        }
        #[cfg(not(any(unix, windows)))]
        {
            let _ = name;
            Err("Dynamic symbol lookup unsupported on this platform".to_string())
        }
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Raw platform handle (`void*` from `dlopen` / `HMODULE` from `LoadLibraryW`) as an integer,
    /// useful for asserting that successive hot reloads opened distinct OS library instances.
    pub fn raw_handle(&self) -> usize {
        self.handle as usize
    }
}

impl Drop for HotLibrary {
    fn drop(&mut self) {
        if !self.close_on_drop || self.handle.is_null() {
            return;
        }
        #[cfg(unix)]
        {
            use std::ffi::{c_int, c_void};
            unsafe extern "C" {
                fn dlclose(handle: *mut c_void) -> c_int;
            }
            let _ = unsafe { dlclose(self.handle) };
        }
        #[cfg(windows)]
        {
            use std::ffi::c_void;
            unsafe extern "system" {
                fn FreeLibrary(h_lib_module: *mut c_void) -> i32;
            }
            let _ = unsafe { FreeLibrary(self.handle) };
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hash_platform_source_dir_matches_compile_time_source_hash() {
        let computed = hash_platform_source_dir(Path::new(env!("CARGO_MANIFEST_DIR")))
            .expect("hash_platform_source_dir should succeed");
        assert_eq!(computed.len(), 16);
        assert_eq!(computed, PLATFORM_SOURCE_HASH);
        assert_eq!(runtime_platform_source_hash(), PLATFORM_SOURCE_HASH);
        assert_eq!(runtime_platform_build_id(), PLATFORM_BUILD_ID);
        assert_eq!(runtime_rustc_version(), PLATFORM_RUSTC_VERSION);
        assert!(PLATFORM_BUILD_ID.starts_with(PLATFORM_SOURCE_HASH));
        assert!(!PLATFORM_RUSTC_VERSION.is_empty());
    }

    #[test]
    fn verify_hot_module_abi_accepts_match_and_reports_all_mismatches() {
        assert_eq!(
            verify_hot_module_abi(1, 1, runtime_rustc_version(), runtime_platform_build_id()),
            Ok(())
        );

        let abi_err =
            verify_hot_module_abi(2, 1, runtime_rustc_version(), runtime_platform_build_id())
                .unwrap_err();
        assert_eq!(
            abi_err,
            HotModuleAbiError::AbiVersionMismatch {
                expected: 2,
                actual: 1,
            }
        );
        assert!(abi_err.to_string().contains("ABI version mismatch"));

        let rustc_err =
            verify_hot_module_abi(1, 1, "rustc 1.0.0 (fake)", runtime_platform_build_id())
                .unwrap_err();
        assert_eq!(
            rustc_err,
            HotModuleAbiError::RustcVersionMismatch {
                expected: runtime_rustc_version().to_string(),
                actual: "rustc 1.0.0 (fake)".to_string(),
            }
        );
        assert!(rustc_err.to_string().contains("rustc version mismatch"));

        let build_id_err = verify_hot_module_abi(
            1,
            1,
            runtime_rustc_version(),
            "0000000000000000-0000000000000000",
        )
        .unwrap_err();
        assert_eq!(
            build_id_err,
            HotModuleAbiError::PlatformBuildIdMismatch {
                expected: runtime_platform_build_id().to_string(),
                actual: "0000000000000000-0000000000000000".to_string(),
            }
        );
        assert!(build_id_err.to_string().contains("build ID mismatch"));
    }

    #[test]
    fn next_lazy_image_seq_is_strictly_monotonic() {
        let a = next_lazy_image_seq();
        let b = next_lazy_image_seq();
        let c = next_lazy_image_seq();
        assert!(a >= 1);
        assert_eq!(b, a + 1);
        assert_eq!(c, b + 1);
    }
}
