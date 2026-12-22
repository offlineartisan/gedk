//! End-to-end integration tests for `gedk` hot reload, pinned `gedk` snapshots,
//! C-ABI module header verification, git worktree isolation, and scope-aware Cargo JSON
//! diagnostic attribution.
//!
//! Every test builds real temporary Rust `cdylib` crates with `cargo --offline` (zero crates.io
//! dependencies), exercises real `git` repositories and `git worktree` checkouts, and loads real
//! compiled shared libraries via [`HotLibrary::open`] and [`stage_library`].

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use gedk::prelude::*;
use gedk::testing::TestApp;
use gedk::{
    AgentStartRequest, AgentStartResponse, AgentThreadSnapshot, AgentTransport, BuildErrorOrigin,
    CargoBuildSpec, CargoFixHereReloader, FixHereApplyPlan, FixHereConfig, FixHereController,
    FixHereMessage, FixHereReloadContext, FixHereReloadPrepared, FixHereReloadState,
    FixHereReloader, FixHereScope, HotLibrary, HotModuleAbiError, HotModuleAbiHeader,
    GedkSnapshot, PLATFORM_BUILD_ID, PLATFORM_RUSTC_VERSION, hash_platform_source_dir,
    runtime_platform_build_id, runtime_platform_source_hash, runtime_rustc_version, stage_library,
};

static TEMP_DIR_SEQ: AtomicUsize = AtomicUsize::new(1);

struct TempDir(PathBuf);

impl TempDir {
    fn new(label: &str) -> Self {
        let seq = TEMP_DIR_SEQ.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "gedk-hot-reload-e2e-{label}-{}-{seq}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).expect("create temp dir");
        Self(dir)
    }

    fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn cdylib_filename(crate_name: &str) -> String {
    if cfg!(target_os = "macos") {
        format!("lib{crate_name}.dylib")
    } else if cfg!(windows) {
        format!("{crate_name}.dll")
    } else {
        format!("lib{crate_name}.so")
    }
}

fn exe_filename(bin_name: &str) -> String {
    if cfg!(windows) {
        format!("{bin_name}.exe")
    } else {
        bin_name.to_string()
    }
}

fn escape_toml_str(path: &Path) -> String {
    let mut out = String::new();
    for ch in path.to_string_lossy().chars() {
        match ch {
            '\\' => out.push_str("\\\\"),
            '"' => out.push_str("\\\""),
            other => out.push(other),
        }
    }
    out
}

fn git(dir: &Path, args: &[&str]) {
    let out = Command::new("git")
        .args(args)
        .current_dir(dir)
        .env("GIT_AUTHOR_NAME", "Gedk Test")
        .env("GIT_AUTHOR_EMAIL", "test@gedk.local")
        .env("GIT_COMMITTER_NAME", "Gedk Test")
        .env("GIT_COMMITTER_EMAIL", "test@gedk.local")
        .output()
        .expect("spawn git");
    assert!(
        out.status.success(),
        "git {:?} in {} failed:\nstdout: {}\nstderr: {}",
        args,
        dir.display(),
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr),
    );
}

fn copy_rs_tree(src: &Path, dst: &Path) {
    fs::create_dir_all(dst).expect("create dst dir");
    for entry in fs::read_dir(src).expect("read src dir") {
        let entry = entry.expect("dir entry");
        let src_path = entry.path();
        let dst_path = dst.join(entry.file_name());
        if src_path.is_dir() {
            copy_rs_tree(&src_path, &dst_path);
        } else if src_path.is_file() && src_path.extension().and_then(|e| e.to_str()) == Some("rs")
        {
            fs::copy(&src_path, &dst_path).expect("copy rs file");
        }
    }
}

/// Copies `crates/gedk-platform`'s manifest and `src/` tree from the real repository so
/// [`hash_platform_source_dir`] matches the running test binary's [`runtime_platform_source_hash`].
fn copy_real_platform_sources(dst_platform_dir: &Path) {
    let real_platform = Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .expect("crates dir")
        .join("gedk-platform");
    assert!(
        real_platform.join("Cargo.toml").is_file(),
        "expected real gedk-platform at {}",
        real_platform.display()
    );
    fs::create_dir_all(dst_platform_dir).expect("create platform dir");
    fs::copy(
        real_platform.join("Cargo.toml"),
        dst_platform_dir.join("Cargo.toml"),
    )
    .expect("copy platform Cargo.toml");
    let real_readme = real_platform.join("README.md");
    if real_readme.is_file() {
        fs::copy(&real_readme, dst_platform_dir.join("README.md")).expect("copy platform README");
    }
    copy_rs_tree(&real_platform.join("src"), &dst_platform_dir.join("src"));
    let real_csrc = real_platform.join("csrc");
    if real_csrc.is_dir() {
        let dst_csrc = dst_platform_dir.join("csrc");
        fs::create_dir_all(&dst_csrc).expect("create platform csrc dir");
        for name in ["pull_scene.c", "pull_scene.h"] {
            let src = real_csrc.join(name);
            if src.is_file() {
                fs::copy(&src, dst_csrc.join(name)).expect("copy platform csrc file");
            }
        }
    }

    let computed =
        hash_platform_source_dir(dst_platform_dir).expect("hash copied platform sources");
    assert_eq!(
        computed,
        runtime_platform_source_hash(),
        "copied gedk-platform source hash must match running test binary"
    );
}

/// Writes source text with a slight pause so filesystems with coarse mtime granularity always
/// observe a fresh modification timestamp for Cargo fingerprinting.
fn write_source_fresh(path: &Path, contents: &str) {
    std::thread::sleep(Duration::from_millis(20));
    fs::write(path, contents).expect("write source file");
}

#[repr(C)]
struct DemoApi {
    header: HotModuleAbiHeader,
    read_label: extern "C" fn(buf: *mut u8, cap: usize) -> usize,
}

const DEMO_ABI_VERSION: u32 = 1;

fn load_demo_library(staged_path: &Path) -> (HotLibrary, String) {
    let lib = unsafe { HotLibrary::open(staged_path) }
        .unwrap_or_else(|e| panic!("HotLibrary::open({}) failed: {e}", staged_path.display()));
    let api_fn: extern "C" fn() -> *const DemoApi =
        unsafe { lib.symbol(c"demo_api").expect("resolve demo_api symbol") };
    let api_ptr = api_fn();
    assert!(!api_ptr.is_null(), "demo_api returned null");
    let api = unsafe { &*api_ptr };
    unsafe { api.header.verify(DEMO_ABI_VERSION) }
        .expect("demo hot module ABI header must verify against running host");
    let mut buf = [0u8; 256];
    let len = (api.read_label)(buf.as_mut_ptr(), buf.len());
    let label = std::str::from_utf8(&buf[..len])
        .expect("valid utf-8 label")
        .to_string();
    (lib, label)
}

struct E2eFixture {
    _tmp: TempDir,
    kit_root: PathBuf,
    app_repo: PathBuf,
    snap_cache: PathBuf,
    hot_target: PathBuf,
    stage_dir: PathBuf,
}

impl E2eFixture {
    fn new(label: &str) -> Self {
        let tmp = TempDir::new(label);
        let kit_root = tmp.path().join("kit-repo");
        let app_repo = tmp.path().join("app-repo");
        let snap_cache = tmp.path().join("snap-cache");
        let hot_target = tmp.path().join("hot-target");
        let stage_dir = tmp.path().join("stage");

        // 1. Minimal fake `gedk` workspace matching `GEDK_PATCH_CRATES`.
        //    `gedk` itself has ZERO crates.io dependencies; `gedk-platform`
        //    mirrors the real source tree so `hash_platform_source_dir` matches the live test
        //    binary, while nothing in the tiny fixture compiles `gedk-platform`.
        fs::create_dir_all(kit_root.join("crates/gedk/src")).unwrap();
        fs::create_dir_all(kit_root.join("crates/gedk-platform-dylib/src")).unwrap();

        fs::write(
            kit_root.join("Cargo.toml"),
            r#"[workspace]
resolver = "2"
members = [
    "crates/gedk",
    "crates/gedk-platform",
    "crates/gedk-platform-dylib",
]

[workspace.package]
version = "0.1.0"
edition = "2024"
authors = ["Gedk Test"]
license = "MIT"
repository = "https://example.invalid/gedk"
rust-version = "1.85"
"#,
        )
        .unwrap();

        fs::write(
            kit_root.join("crates/gedk/Cargo.toml"),
            r#"[package]
name = "gedk"
version = "0.1.0"
edition = "2024"
"#,
        )
        .unwrap();
        fs::write(
            kit_root.join("crates/gedk/src/lib.rs"),
            "pub fn kit_banner() -> &'static str {\n    \"kit-v1\"\n}\n",
        )
        .unwrap();

        copy_real_platform_sources(&kit_root.join("crates/gedk-platform"));

        fs::write(
            kit_root.join("crates/gedk-platform-dylib/Cargo.toml"),
            r#"[package]
name = "gedk-platform-dylib"
version = "0.1.0"
edition = "2024"

[lib]
crate-type = ["rlib"]
"#,
        )
        .unwrap();
        fs::write(
            kit_root.join("crates/gedk-platform-dylib/src/lib.rs"),
            "pub const SOURCE_TAG: &str = \"plat-dylib-v1\";\n",
        )
        .unwrap();

        git(&kit_root, &["init"]);
        git(&kit_root, &["add", "."]);
        git(&kit_root, &["commit", "-m", "initial fake gedk"]);

        // 2. Minimal fake `app` workspace with `[patch.crates-io]` and a real `cdylib` member.
        fs::create_dir_all(app_repo.join("src")).unwrap();
        fs::create_dir_all(app_repo.join("hot/src")).unwrap();

        let kit_crate_path = escape_toml_str(&kit_root.join("crates/gedk"));

        fs::write(
            app_repo.join("Cargo.toml"),
            format!(
                r#"[workspace]
resolver = "2"
members = [".", "hot"]

[package]
name = "demo_app"
version = "0.1.0"
edition = "2024"

[dependencies]
gedk = "0.1.0"

[patch.crates-io]
gedk = {{ path = "{kit_crate_path}" }}
"#
            ),
        )
        .unwrap();

        fs::write(
            app_repo.join("src/lib.rs"),
            "pub fn app_label() -> &'static str {\n    \"app-v1\"\n}\n",
        )
        .unwrap();
        fs::write(
            app_repo.join("src/main.rs"),
            "fn main() {\n    let _ = (demo_app::app_label(), gedk::kit_banner());\n}\n",
        )
        .unwrap();

        fs::write(
            app_repo.join("hot/Cargo.toml"),
            r#"[package]
name = "demo_hot"
version = "0.1.0"
edition = "2024"

[lib]
crate-type = ["cdylib"]

[dependencies]
demo_app = { path = ".." }
gedk = "0.1.0"
"#,
        )
        .unwrap();

        let rustc_lit = format!("{PLATFORM_RUSTC_VERSION:?}");
        let build_id_lit = format!("{PLATFORM_BUILD_ID:?}");
        fs::write(
            app_repo.join("hot/src/lib.rs"),
            format!(
                r#"#[repr(C)]
pub struct DemoAbiHeader {{
    pub abi_version: u32,
    pub rustc_version_ptr: *const u8,
    pub rustc_version_len: usize,
    pub platform_build_id_ptr: *const u8,
    pub platform_build_id_len: usize,
}}

unsafe impl Sync for DemoAbiHeader {{}}

#[repr(C)]
pub struct DemoApi {{
    pub header: DemoAbiHeader,
    pub read_label: extern "C" fn(buf: *mut u8, cap: usize) -> usize,
}}

unsafe impl Sync for DemoApi {{}}

const RUSTC_VER: &str = {rustc_lit};
const BUILD_ID: &str = {build_id_lit};

extern "C" fn read_label(buf: *mut u8, cap: usize) -> usize {{
    let combined = format!("{{}} / {{}}", demo_app::app_label(), gedk::kit_banner());
    let bytes = combined.as_bytes();
    let n = bytes.len().min(cap);
    if !buf.is_null() && n > 0 {{
        unsafe {{
            std::ptr::copy_nonoverlapping(bytes.as_ptr(), buf, n);
        }}
    }}
    n
}}

static API: DemoApi = DemoApi {{
    header: DemoAbiHeader {{
        abi_version: {DEMO_ABI_VERSION},
        rustc_version_ptr: RUSTC_VER.as_ptr(),
        rustc_version_len: RUSTC_VER.len(),
        platform_build_id_ptr: BUILD_ID.as_ptr(),
        platform_build_id_len: BUILD_ID.len(),
    }},
    read_label,
}};

#[unsafe(no_mangle)]
pub extern "C" fn demo_api() -> *const DemoApi {{
    &API
}}
"#
            ),
        )
        .unwrap();

        // Ignore build output in git status checks.
        fs::write(app_repo.join(".gitignore"), "/target\n").unwrap();

        git(&app_repo, &["init"]);
        git(&app_repo, &["add", "."]);
        git(&app_repo, &["commit", "-m", "initial fake app"]);

        Self {
            _tmp: tmp,
            kit_root,
            app_repo,
            snap_cache,
            hot_target,
            stage_dir,
        }
    }

    fn hot_spec(&self) -> CargoBuildSpec {
        CargoBuildSpec::cargo(
            ["build", "--offline", "-p", "demo_hot"],
            self.app_repo
                .join("target/debug")
                .join(cdylib_filename("demo_hot")),
        )
        .working_dir(&self.app_repo)
    }

    fn full_spec(&self) -> CargoBuildSpec {
        CargoBuildSpec::cargo(
            ["build", "--offline", "--bin", "demo_app"],
            self.app_repo
                .join("target/debug")
                .join(exe_filename("demo_app")),
        )
        .working_dir(&self.app_repo)
    }

    fn reloader(&self, pin_snapshot: bool) -> CargoFixHereReloader {
        CargoFixHereReloader::with_hot_reload(
            ["src/", "hot/src/"],
            self.hot_spec(),
            self.full_spec(),
        )
        .restart_paths(["src/main.rs"])
        .gedk_source(&self.kit_root)
        .snapshot_cache_dir(&self.snap_cache)
        .pin_gedk_snapshot(pin_snapshot)
        .hot_target_dir(&self.hot_target)
        .stage_dir(&self.stage_dir)
    }
}

// =================================================================================================
// Test 1: Pinned snapshot hot-reloads app while live gedk checkout is broken
// =================================================================================================

#[test]
fn e2e_pinned_snapshot_hot_reloads_app_while_live_gedk_is_broken() {
    if !cfg!(unix) {
        return;
    }

    let fx = E2eFixture::new("pinned-snapshot");

    // Generate a real Cargo.lock before pinning so we can assert hot-reload never mutates it.
    let gen_lock = Command::new("cargo")
        .args(["generate-lockfile", "--offline"])
        .current_dir(&fx.app_repo)
        .output()
        .expect("run cargo generate-lockfile");
    assert!(
        gen_lock.status.success(),
        "cargo generate-lockfile failed: {}",
        String::from_utf8_lossy(&gen_lock.stderr)
    );
    let lock_path = fx.app_repo.join("Cargo.lock");
    let lock_before = fs::read_to_string(&lock_path).expect("read initial Cargo.lock");

    // Capture the pinned snapshot explicitly via GedkSnapshot::capture_if_matching,
    // and confirm CargoFixHereReloader::ensure_pinned_snapshot reuses the exact same snapshot.
    let captured = GedkSnapshot::capture_if_matching(
        &fx.kit_root,
        &fx.snap_cache,
        runtime_platform_build_id(),
        Some(runtime_platform_source_hash()),
        hash_platform_source_dir,
    )
    .expect("capture pinned snapshot");
    assert!(GedkSnapshot::is_complete(&captured.snapshot_dir));

    let reloader = fx.reloader(true);
    let ensured = reloader
        .ensure_pinned_snapshot()
        .expect("ensure_pinned_snapshot")
        .expect("snapshot must be Some when pinning is enabled");
    assert_eq!(ensured, captured);

    // Corrupt the live gedk checkout with invalid Rust syntax!
    write_source_fresh(
        &fx.kit_root.join("crates/gedk/src/lib.rs"),
        "BROKEN SYNTAX {{{\n",
    );

    // Edit the app source cleanly from "app-v1" to "app-v2".
    write_source_fresh(
        &fx.app_repo.join("src/lib.rs"),
        "pub fn app_label() -> &'static str {\n    \"app-v2\"\n}\n",
    );

    let ctx = FixHereReloadContext {
        scope: FixHereScope::App,
        target_dir: fx.app_repo.clone(),
        base_commit: None,
        changed_files: vec!["src/lib.rs".to_string()],
    };

    let plan = reloader.plan(&ctx);
    assert!(
        matches!(plan, FixHereApplyPlan::HotReload { .. }),
        "expected HotReload plan, got {plan:?}"
    );

    let prepared = reloader.prepare(&ctx, &plan);
    let staged = match prepared {
        FixHereReloadPrepared::HotReady {
            artifact_path: Some(path),
            ..
        } => path,
        other => panic!("expected HotReady with artifact_path, got {other:?}"),
    };

    let (_lib, label) = load_demo_library(&staged);
    assert_eq!(label, "app-v2 / kit-v1");

    // Cargo.lock must remain completely untouched.
    let lock_after = fs::read_to_string(&lock_path).expect("read Cargo.lock after reload");
    assert_eq!(
        lock_after, lock_before,
        "hot-reload build with pinned snapshot must not mutate Cargo.lock"
    );
    // Isolated hot target directory must hold the build artifacts, not app_repo/target.
    assert!(
        fx.hot_target
            .join("debug")
            .join(cdylib_filename("demo_hot"))
            .is_file(),
        "hot_target_dir should receive the compiled cdylib"
    );
}

// =================================================================================================
// Test 2: Multi-generation hot reload loads fresh code every time with distinct handles
// =================================================================================================

#[test]
fn e2e_multi_generation_hot_reload_loads_fresh_code_every_time() {
    if !cfg!(unix) {
        return;
    }

    let fx = E2eFixture::new("multi-gen");
    let reloader = fx.reloader(true);
    let ctx = FixHereReloadContext {
        scope: FixHereScope::App,
        target_dir: fx.app_repo.clone(),
        base_commit: None,
        changed_files: vec!["src/lib.rs".to_string()],
    };
    let plan = reloader.plan(&ctx);
    assert!(matches!(plan, FixHereApplyPlan::HotReload { .. }));

    let mut live_handles: Vec<HotLibrary> = Vec::new();
    let mut staged_paths: Vec<PathBuf> = Vec::new();
    let mut raw_handles: Vec<usize> = Vec::new();

    for (idx, gen_tag) in ["gen-1", "gen-2", "gen-3"].iter().enumerate() {
        // Vary comment length across generations so byte size + mtime always change.
        let pad = "+".repeat(idx + 1);
        write_source_fresh(
            &fx.app_repo.join("src/lib.rs"),
            &format!("// {pad}\npub fn app_label() -> &'static str {{\n    \"{gen_tag}\"\n}}\n"),
        );

        let prepared = reloader.prepare(&ctx, &plan);
        let staged = match prepared {
            FixHereReloadPrepared::HotReady {
                artifact_path: Some(path),
                ..
            } => path,
            other => panic!("generation {gen_tag} expected HotReady, got {other:?}"),
        };

        let (lib, label) = load_demo_library(&staged);
        assert_eq!(label, format!("{gen_tag} / kit-v1"));
        assert_ne!(lib.raw_handle(), 0);
        staged_paths.push(staged);
        raw_handles.push(lib.raw_handle());
        live_handles.push(lib);
    }

    // All 3 staged filenames and OS dlopen handles must be pairwise distinct.
    assert_ne!(staged_paths[0], staged_paths[1]);
    assert_ne!(staged_paths[1], staged_paths[2]);
    assert_ne!(staged_paths[0], staged_paths[2]);

    assert_ne!(raw_handles[0], raw_handles[1]);
    assert_ne!(raw_handles[1], raw_handles[2]);
    assert_ne!(raw_handles[0], raw_handles[2]);

    // Keeping all 3 handles mapped simultaneously: each handle still reports its own generation.
    for (lib, expected_gen) in live_handles.iter().zip(["gen-1", "gen-2", "gen-3"]) {
        let api_fn: extern "C" fn() -> *const DemoApi =
            unsafe { lib.symbol(c"demo_api").expect("resolve demo_api") };
        let api = unsafe { &*api_fn() };
        let mut buf = [0u8; 128];
        let len = (api.read_label)(buf.as_mut_ptr(), buf.len());
        let label = std::str::from_utf8(&buf[..len]).unwrap();
        assert_eq!(label, format!("{expected_gen} / kit-v1"));
    }
}

// =================================================================================================
// Test 3: Gedk UI edit in isolated git worktree hot-reloads while primary kit is broken
// =================================================================================================

#[test]
fn e2e_gedk_ui_edit_in_isolated_worktree_hot_reloads_live_while_primary_kit_is_broken() {
    if !cfg!(unix) {
        return;
    }

    let fx = E2eFixture::new("kit-worktree");
    let kit_wt = fx._tmp.path().join("kit-worktree");
    git(
        &fx.kit_root,
        &[
            "worktree",
            "add",
            "-b",
            "fix/kit-ui",
            kit_wt.to_string_lossy().as_ref(),
            "HEAD",
        ],
    );

    // Corrupt the PRIMARY gedk checkout with broken Rust syntax!
    write_source_fresh(
        &fx.kit_root.join("crates/gedk/src/lib.rs"),
        "BROKEN PRIMARY KIT SYNTAX {{{\n",
    );

    // Cleanly edit the isolated worktree's gedk UI crate.
    write_source_fresh(
        &kit_wt.join("crates/gedk/src/lib.rs"),
        "pub fn kit_banner() -> &'static str {\n    \"kit-v2-from-worktree\"\n}\n",
    );

    let reloader = fx.reloader(true).gedk_hot_reload(
        ["crates/gedk/src/"],
        ["crates/gedk-platform/"],
        ["*.md"],
    );

    let kit_ctx = FixHereReloadContext {
        scope: FixHereScope::Gedk,
        target_dir: kit_wt.clone(),
        base_commit: None,
        changed_files: vec!["crates/gedk/src/lib.rs".to_string()],
    };

    let plan = reloader.plan(&kit_ctx);
    assert!(
        matches!(plan, FixHereApplyPlan::HotReload { .. }),
        "expected HotReload for gedk UI edit, got {plan:?}"
    );

    let prepared = reloader.prepare(&kit_ctx, &plan);
    let staged = match prepared {
        FixHereReloadPrepared::HotReady {
            artifact_path: Some(path),
            ..
        } => path,
        other => panic!("expected HotReady for gedk worktree reload, got {other:?}"),
    };

    let (_lib1, label1) = load_demo_library(&staged);
    assert_eq!(label1, "app-v1 / kit-v2-from-worktree");

    // Subsequent App-scoped hot reload must retain the hot-reloaded gedk snapshot even
    // though the primary gedk checkout is still broken.
    write_source_fresh(
        &fx.app_repo.join("src/lib.rs"),
        "pub fn app_label() -> &'static str {\n    \"app-v2\"\n}\n",
    );
    let app_ctx = FixHereReloadContext {
        scope: FixHereScope::App,
        target_dir: fx.app_repo.clone(),
        base_commit: None,
        changed_files: vec!["src/lib.rs".to_string()],
    };
    let app_plan = reloader.plan(&app_ctx);
    assert!(matches!(app_plan, FixHereApplyPlan::HotReload { .. }));
    let app_staged = match reloader.prepare(&app_ctx, &app_plan) {
        FixHereReloadPrepared::HotReady {
            artifact_path: Some(path),
            ..
        } => path,
        other => panic!("expected follow-up App HotReady, got {other:?}"),
    };
    let (_lib2, label2) = load_demo_library(&app_staged);
    assert_eq!(label2, "app-v2 / kit-v2-from-worktree");

    // Editing `crates/gedk-platform/src/lib.rs` in the worktree must plan RestartRequired.
    let plat_ctx = FixHereReloadContext {
        scope: FixHereScope::Gedk,
        target_dir: kit_wt.clone(),
        base_commit: None,
        changed_files: vec!["crates/gedk-platform/src/lib.rs".to_string()],
    };
    let plat_plan = reloader.plan(&plat_ctx);
    assert!(
        matches!(plat_plan, FixHereApplyPlan::RestartRequired { .. }),
        "expected RestartRequired when gedk-platform is modified, got {plat_plan:?}"
    );

    // Even if `prepare` is called with a HotReload plan after `gedk-platform` sources
    // diverge from the running host's hash, `prepare` must detect the hash mismatch and fall back
    // to `RestartReady`.
    let wt_plat_lib = kit_wt.join("crates/gedk-platform/src/lib.rs");
    let orig_plat = fs::read_to_string(&wt_plat_lib).expect("read wt platform lib.rs");
    write_source_fresh(
        &wt_plat_lib,
        &format!("{orig_plat}\n// platform source drift for e2e test\n"),
    );
    let drifted = reloader.prepare(
        &kit_ctx,
        &FixHereApplyPlan::HotReload {
            summary: "Rebuilding gedk UI module…".to_string(),
        },
    );
    match drifted {
        FixHereReloadPrepared::RestartReady { reason, .. } => {
            assert!(
                reason.contains("gedk-platform"),
                "expected platform drift reason, got: {reason}"
            );
        }
        other => panic!("expected RestartReady on platform source hash drift, got {other:?}"),
    }
}

// =================================================================================================
// Test 4: Real cdylib ABI header rejects version, rustc, and platform build ID mismatches
// =================================================================================================

#[test]
fn e2e_abi_header_rejects_platform_build_id_rustc_and_version_mismatches() {
    if !cfg!(unix) {
        return;
    }

    let tmp = TempDir::new("abi-header");
    let crate_dir = tmp.path().join("abi_probe");
    let stage_dir = tmp.path().join("stage");
    fs::create_dir_all(crate_dir.join("src")).unwrap();

    fs::write(
        crate_dir.join("Cargo.toml"),
        r#"[package]
name = "abi_probe"
version = "0.1.0"
edition = "2024"

[lib]
crate-type = ["cdylib"]
"#,
    )
    .unwrap();

    let rustc_lit = format!("{PLATFORM_RUSTC_VERSION:?}");
    let build_id_lit = format!("{PLATFORM_BUILD_ID:?}");
    let fake_rustc = "rustc 1.0.0-mismatch (000000000 1970-01-01)";
    let fake_build_id = "0000000000000000-deadbeef-mismatch";

    fs::write(
        crate_dir.join("src/lib.rs"),
        format!(
            r#"#[repr(C)]
#[derive(Clone, Copy)]
pub struct AbiHeader {{
    pub abi_version: u32,
    pub rustc_version_ptr: *const u8,
    pub rustc_version_len: usize,
    pub platform_build_id_ptr: *const u8,
    pub platform_build_id_len: usize,
}}

const fn mk_header(abi_version: u32, rustc: &'static str, build_id: &'static str) -> AbiHeader {{
    AbiHeader {{
        abi_version,
        rustc_version_ptr: rustc.as_ptr(),
        rustc_version_len: rustc.len(),
        platform_build_id_ptr: build_id.as_ptr(),
        platform_build_id_len: build_id.len(),
    }}
}}

const HOST_RUSTC: &str = {rustc_lit};
const HOST_BUILD_ID: &str = {build_id_lit};
const WRONG_RUSTC: &str = {fake_rustc:?};
const WRONG_BUILD_ID: &str = {fake_build_id:?};

#[unsafe(no_mangle)]
pub extern "C" fn header_valid() -> AbiHeader {{
    mk_header(7, HOST_RUSTC, HOST_BUILD_ID)
}}

#[unsafe(no_mangle)]
pub extern "C" fn header_wrong_version() -> AbiHeader {{
    mk_header(6, HOST_RUSTC, HOST_BUILD_ID)
}}

#[unsafe(no_mangle)]
pub extern "C" fn header_wrong_rustc() -> AbiHeader {{
    mk_header(7, WRONG_RUSTC, HOST_BUILD_ID)
}}

#[unsafe(no_mangle)]
pub extern "C" fn header_wrong_build_id() -> AbiHeader {{
    mk_header(7, HOST_RUSTC, WRONG_BUILD_ID)
}}
"#
        ),
    )
    .unwrap();

    let out = Command::new("cargo")
        .args(["build", "--offline"])
        .current_dir(&crate_dir)
        .output()
        .expect("build abi_probe cdylib");
    assert!(
        out.status.success(),
        "abi_probe build failed:\n{}",
        String::from_utf8_lossy(&out.stderr)
    );

    let built = crate_dir
        .join("target/debug")
        .join(cdylib_filename("abi_probe"));
    let staged = stage_library(&built, &stage_dir, 1).expect("stage abi_probe");
    let lib = unsafe { HotLibrary::open(&staged) }.expect("open staged abi_probe");

    type HeaderFn = extern "C" fn() -> HotModuleAbiHeader;

    let f_valid: HeaderFn = unsafe { lib.symbol(c"header_valid").expect("symbol header_valid") };
    assert_eq!(unsafe { f_valid().verify(7) }, Ok(()));

    let f_wrong_ver: HeaderFn = unsafe {
        lib.symbol(c"header_wrong_version")
            .expect("symbol header_wrong_version")
    };
    assert_eq!(
        unsafe { f_wrong_ver().verify(7) },
        Err(HotModuleAbiError::AbiVersionMismatch {
            expected: 7,
            actual: 6,
        })
    );

    let f_wrong_rustc: HeaderFn = unsafe {
        lib.symbol(c"header_wrong_rustc")
            .expect("symbol header_wrong_rustc")
    };
    assert_eq!(
        unsafe { f_wrong_rustc().verify(7) },
        Err(HotModuleAbiError::RustcVersionMismatch {
            expected: runtime_rustc_version().to_string(),
            actual: fake_rustc.to_string(),
        })
    );

    let f_wrong_build: HeaderFn = unsafe {
        lib.symbol(c"header_wrong_build_id")
            .expect("symbol header_wrong_build_id")
    };
    assert_eq!(
        unsafe { f_wrong_build().verify(7) },
        Err(HotModuleAbiError::PlatformBuildIdMismatch {
            expected: runtime_platform_build_id().to_string(),
            actual: fake_build_id.to_string(),
        })
    );
}

// =================================================================================================
// Test 5: Cargo JSON error attribution distinguishes app vs external gedk errors,
//         and FixHereController refuses to send ExternalDependency errors to the agent
// =================================================================================================

struct ControllerView {
    fix_here: Entity<FixHereController>,
}

impl Render for ControllerView {
    fn render(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
        div()
            .size_full()
            .child(button("target-btn", "Target"))
            .fix_here_host(&self.fix_here)
    }
}

struct RecordingTransport {
    starts: Mutex<Vec<AgentStartRequest>>,
    sends: Mutex<Vec<(String, String)>>,
}

impl RecordingTransport {
    fn new() -> Self {
        Self {
            starts: Mutex::new(Vec::new()),
            sends: Mutex::new(Vec::new()),
        }
    }
}

impl AgentTransport for RecordingTransport {
    fn name(&self) -> &str {
        "E2E Mock Transport"
    }

    fn start_thread(&self, req: &AgentStartRequest) -> Result<AgentStartResponse, String> {
        self.starts.lock().unwrap().push(req.clone());
        Ok(AgentStartResponse {
            thread_id: "e2e-thread-1".to_string(),
            link: None,
            initial_reply: Some("Done.".to_string()),
            status: Some("completed".to_string()),
        })
    }

    fn send_message(&self, thread_id: &str, message: &str) -> Result<Option<String>, String> {
        self.sends
            .lock()
            .unwrap()
            .push((thread_id.to_string(), message.to_string()));
        Ok(Some("Fixing error.".to_string()))
    }

    fn poll_thread(&self, thread_id: &str) -> Result<AgentThreadSnapshot, String> {
        Ok(AgentThreadSnapshot {
            thread_id: thread_id.to_string(),
            status: "completed".to_string(),
            messages: vec![FixHereMessage::agent("Done.")],
            ..Default::default()
        })
    }
}

struct ReplayFailedReloader {
    prepared: Mutex<FixHereReloadPrepared>,
}

impl ReplayFailedReloader {
    fn new(initial: FixHereReloadPrepared) -> Self {
        Self {
            prepared: Mutex::new(initial),
        }
    }

    fn set(&self, next: FixHereReloadPrepared) {
        *self.prepared.lock().unwrap() = next;
    }
}

impl FixHereReloader for ReplayFailedReloader {
    fn plan(&self, _ctx: &FixHereReloadContext) -> FixHereApplyPlan {
        FixHereApplyPlan::HotReload {
            summary: "Rebuilding UI module…".to_string(),
        }
    }

    fn prepare(
        &self,
        _ctx: &FixHereReloadContext,
        _plan: &FixHereApplyPlan,
    ) -> FixHereReloadPrepared {
        self.prepared.lock().unwrap().clone()
    }
}

fn pump_until(
    harness: &mut TestApp<ControllerView>,
    what: &str,
    mut done: impl FnMut(&TestApp<ControllerView>) -> bool,
) {
    for _ in 0..2_000 {
        harness.app_mut().drain_foreground_tasks();
        if done(harness) {
            harness.draw();
            return;
        }
        std::thread::sleep(Duration::from_millis(2));
    }
    panic!("timed out waiting until {what}");
}

#[test]
fn e2e_cargo_json_error_attribution_distinguishes_app_vs_external_gedk_errors() {
    if !cfg!(unix) {
        return;
    }

    let fx = E2eFixture::new("diag-attribution");
    // Disable snapshot pinning so Case B compiles directly against the broken live gedk.
    let reloader = fx.reloader(false);
    let ctx = FixHereReloadContext {
        scope: FixHereScope::App,
        target_dir: fx.app_repo.clone(),
        base_commit: None,
        changed_files: vec!["src/lib.rs".to_string()],
    };
    let hot_plan = FixHereApplyPlan::HotReload {
        summary: "Rebuilding UI module…".to_string(),
    };

    // Case A: Inject a real Rust compile error into `<app_repo>/src/lib.rs`.
    write_source_fresh(
        &fx.app_repo.join("src/lib.rs"),
        "pub fn app_label() -> &'static str {\n    undefined_app_symbol\n}\n",
    );
    let app_failed = reloader.prepare(&ctx, &hot_plan);
    match &app_failed {
        FixHereReloadPrepared::Failed {
            message,
            diagnostics: Some(diag),
            origin,
        } => {
            assert_eq!(
                *origin,
                BuildErrorOrigin::TargetCheckout,
                "app error must attribute to TargetCheckout; diag:\n{diag}"
            );
            assert!(
                message.contains("undefined_app_symbol") || diag.contains("undefined_app_symbol"),
                "diagnostics should mention failing app symbol; message={message}, diag={diag}"
            );
        }
        other => panic!("expected Failed(TargetCheckout) for Case A, got {other:?}"),
    }

    // Case B: Restore `<app_repo>/src/lib.rs` cleanly and break `<kit_root>/crates/gedk/src/lib.rs`.
    write_source_fresh(
        &fx.app_repo.join("src/lib.rs"),
        "pub fn app_label() -> &'static str {\n    \"app-v1\"\n}\n",
    );
    write_source_fresh(
        &fx.kit_root.join("crates/gedk/src/lib.rs"),
        "pub fn kit_banner() -> &'static str {\n    undefined_external_kit_symbol\n}\n",
    );
    let ext_failed = reloader.prepare(&ctx, &hot_plan);
    match &ext_failed {
        FixHereReloadPrepared::Failed {
            message,
            diagnostics: Some(diag),
            origin:
                BuildErrorOrigin::ExternalDependency {
                    crate_root,
                    sample_file,
                },
        } => {
            let canon_kit = fs::canonicalize(&fx.kit_root).expect("canonicalize kit_root");
            let canon_app = fs::canonicalize(&fx.app_repo).expect("canonicalize app_repo");
            assert!(
                sample_file.starts_with(&canon_kit) && !sample_file.starts_with(&canon_app),
                "expected sample_file under {}, got {}",
                canon_kit.display(),
                sample_file.display()
            );
            assert!(
                crate_root
                    .as_ref()
                    .is_some_and(|root| root.starts_with(&canon_kit)),
                "expected crate_root under {}, got {:?}",
                canon_kit.display(),
                crate_root
            );
            assert!(
                message.contains("undefined_external_kit_symbol")
                    || diag.contains("undefined_external_kit_symbol"),
                "diagnostics should mention failing external kit symbol; message={message}"
            );
        }
        other => panic!("expected Failed(ExternalDependency) for Case B, got {other:?}"),
    }

    // Feed BOTH real `Failed` outcomes into a live `FixHereController` with a fake transport.
    let transport = Arc::new(RecordingTransport::new());
    let replay = Arc::new(ReplayFailedReloader::new(ext_failed));
    let config = FixHereConfig::for_t3_code("Demo App", &fx.app_repo)
        .vendored_gedk(Some(fx.kit_root.clone()))
        .default_use_worktree(false)
        .auto_reload(false)
        .transport(transport.clone())
        .reloader(replay.clone())
        .poll_interval(Duration::from_millis(100))
        .idle_poll_interval(Duration::from_millis(100));

    let mut ctrl_slot: Option<Entity<FixHereController>> = None;
    let mut harness = TestApp::open_window(800.0, 600.0, |app| {
        let ctrl = app.new_entity(|cx| FixHereController::new(config, cx));
        ctrl_slot = Some(ctrl.clone());
        app.new_entity(|_| ControllerView { fix_here: ctrl })
    });
    let fix_here = ctrl_slot.expect("controller initialized");

    // Start an active thread so follow-up messages go through `transport.send_message`.
    harness.app_mut().update_entity(&fix_here, |ctrl, cx| {
        ctrl.send_prompt("Tweak button text".to_string(), cx);
    });
    pump_until(&mut harness, "thread starts", |h| {
        fix_here.read(h.app()).thread_id().is_some()
    });

    // 1. Trigger reload with Case B (`ExternalDependency`): `send_reload_error_to_agent` MUST refuse.
    harness.app_mut().update_entity(&fix_here, |ctrl, cx| {
        ctrl.trigger_reload(cx);
    });
    pump_until(&mut harness, "ExternalDependency failure recorded", |h| {
        matches!(
            fix_here.read(h.app()).reload_state(),
            FixHereReloadState::Failed {
                origin: BuildErrorOrigin::ExternalDependency { .. },
                ..
            }
        )
    });

    let sends_before = transport.sends.lock().unwrap().len();
    let mut dummy_win = Window::new(
        gedk::platform::WindowId::PRIMARY,
        Size::new(px(800.0), px(600.0)),
        1.0,
    );
    harness.app_mut().update_entity(&fix_here, |ctrl, cx| {
        ctrl.send_reload_error_to_agent(&mut dummy_win, cx);
    });
    harness.app_mut().drain_foreground_tasks();
    std::thread::sleep(Duration::from_millis(20));
    harness.app_mut().drain_foreground_tasks();
    assert_eq!(
        transport.sends.lock().unwrap().len(),
        sends_before,
        "ExternalDependency error must NOT be sent to the agent transport"
    );

    // 2. Trigger reload with Case A (`TargetCheckout`): `send_reload_error_to_agent` MUST send.
    replay.set(app_failed);
    harness.app_mut().update_entity(&fix_here, |ctrl, cx| {
        ctrl.trigger_reload(cx);
    });
    pump_until(&mut harness, "TargetCheckout failure recorded", |h| {
        matches!(
            fix_here.read(h.app()).reload_state(),
            FixHereReloadState::Failed {
                origin: BuildErrorOrigin::TargetCheckout,
                ..
            }
        )
    });

    harness.app_mut().update_entity(&fix_here, |ctrl, cx| {
        ctrl.send_reload_error_to_agent(&mut dummy_win, cx);
    });
    pump_until(
        &mut harness,
        "TargetCheckout diagnostic prompt sent",
        |_| transport.sends.lock().unwrap().len() > sends_before,
    );
    let sends = transport.sends.lock().unwrap();
    assert_eq!(sends.len(), sends_before + 1);
    assert!(
        sends.last().unwrap().1.contains("undefined_app_symbol"),
        "expected diagnostic prompt to include compiler error, got: {}",
        sends.last().unwrap().1
    );
}

// =================================================================================================
// Test 6: App worktree hot reload ignores broken primary checkout
// =================================================================================================

#[test]
fn e2e_app_worktree_hot_reload_ignores_dirty_primary_checkout() {
    if !cfg!(unix) {
        return;
    }

    let fx = E2eFixture::new("app-worktree");
    let app_wt = fx._tmp.path().join("app-worktree");
    git(
        &fx.app_repo,
        &[
            "worktree",
            "add",
            "-b",
            "fix/app-wt",
            app_wt.to_string_lossy().as_ref(),
            "HEAD",
        ],
    );

    // Corrupt the PRIMARY app checkout with broken Rust syntax!
    write_source_fresh(
        &fx.app_repo.join("src/lib.rs"),
        "BROKEN PRIMARY APP CHECKOUT {{{\n",
    );

    // Cleanly edit the isolated app worktree.
    write_source_fresh(
        &app_wt.join("src/lib.rs"),
        "pub fn app_label() -> &'static str {\n    \"from-app-worktree\"\n}\n",
    );

    let reloader = fx.reloader(true);
    let ctx = FixHereReloadContext {
        scope: FixHereScope::App,
        target_dir: app_wt.clone(),
        base_commit: None,
        changed_files: vec!["src/lib.rs".to_string()],
    };

    let plan = reloader.plan(&ctx);
    assert!(
        matches!(plan, FixHereApplyPlan::HotReload { .. }),
        "expected HotReload plan for app worktree edit, got {plan:?}"
    );

    let prepared = reloader.prepare(&ctx, &plan);
    let staged = match prepared {
        FixHereReloadPrepared::HotReady {
            artifact_path: Some(path),
            ..
        } => path,
        other => panic!("expected HotReady from app worktree, got {other:?}"),
    };

    let (_lib, label) = load_demo_library(&staged);
    assert_eq!(label, "from-app-worktree / kit-v1");
}

// =================================================================================================
// Test 7: Direct rustc warm-plan fast path completes warm reloads (even --release) in <= 300ms
// =================================================================================================

#[test]
fn e2e_warm_hot_reload_fast_path_completes_under_300ms_including_release_spec() {
    if !cfg!(unix) {
        return;
    }

    let fx = E2eFixture::new("fast-path-300ms");

    let release_hot_spec = CargoBuildSpec::cargo(
        ["build", "--release", "--offline", "-p", "demo_hot"],
        fx.app_repo
            .join("target/release")
            .join(cdylib_filename("demo_hot")),
    )
    .working_dir(&fx.app_repo);

    let reloader = CargoFixHereReloader::with_hot_reload(
        ["src/", "hot/src/"],
        release_hot_spec.clone(),
        fx.full_spec(),
    )
    .restart_paths(["src/main.rs"])
    .gedk_source(&fx.kit_root)
    .snapshot_cache_dir(&fx.snap_cache)
    .pin_gedk_snapshot(true)
    .hot_target_dir(&fx.hot_target)
    .stage_dir(&fx.stage_dir);

    let ctx = FixHereReloadContext {
        scope: FixHereScope::App,
        target_dir: fx.app_repo.clone(),
        base_commit: None,
        changed_files: vec!["src/lib.rs".to_string()],
    };
    let plan = reloader.plan(&ctx);
    assert!(matches!(plan, FixHereApplyPlan::HotReload { .. }));

    // Gen 1 captures the HotBuildPlan via Cargo; Gen 2 populates the fast `-O0` incremental cache.
    for tag in ["warm-1", "warm-2"] {
        write_source_fresh(
            &fx.app_repo.join("src/lib.rs"),
            &format!("pub fn app_label() -> &'static str {{\n    \"{tag}\"\n}}\n"),
        );
        let prepared = reloader.prepare(&ctx, &plan);
        let staged = match prepared {
            FixHereReloadPrepared::HotReady {
                artifact_path: Some(path),
                ..
            } => path,
            other => panic!("{tag} expected HotReady, got {other:?}"),
        };
        let (_lib, label) = load_demo_library(&staged);
        assert_eq!(label, format!("{tag} / kit-v1"));
    }

    // Warm generations must hit the direct rustc fast path and complete end-to-end (prepare +
    // HotLibrary::open + HotModuleAbiHeader::verify + call) in <= 300ms!
    let mut best_ms = f64::INFINITY;
    for tag in ["fast-1", "fast-2", "fast-3"] {
        write_source_fresh(
            &fx.app_repo.join("src/lib.rs"),
            &format!("pub fn app_label() -> &'static str {{\n    \"{tag}\"\n}}\n"),
        );
        let t0 = std::time::Instant::now();
        let prepared = reloader.prepare(&ctx, &plan);
        let staged = match prepared {
            FixHereReloadPrepared::HotReady {
                artifact_path: Some(path),
                ..
            } => path,
            other => panic!("{tag} expected HotReady, got {other:?}"),
        };
        let (_lib, label) = load_demo_library(&staged);
        let elapsed_ms = t0.elapsed().as_secs_f64() * 1000.0;
        assert_eq!(label, format!("{tag} / kit-v1"));
        best_ms = best_ms.min(elapsed_ms);
    }
    assert!(
        best_ms <= 300.0,
        "expected warm fast-path hot reload <= 300ms, best was {best_ms:.1}ms"
    );

    // Persisted plan on disk must work immediately on a brand-new CargoFixHereReloader instance
    // (simulating an app restart) without falling back to Cargo!
    let restarted_reloader = CargoFixHereReloader::with_hot_reload(
        ["src/", "hot/src/"],
        release_hot_spec,
        fx.full_spec(),
    )
    .restart_paths(["src/main.rs"])
    .gedk_source(&fx.kit_root)
    .snapshot_cache_dir(&fx.snap_cache)
    .pin_gedk_snapshot(true)
    .hot_target_dir(&fx.hot_target)
    .stage_dir(&fx.stage_dir);

    write_source_fresh(
        &fx.app_repo.join("src/lib.rs"),
        "pub fn app_label() -> &'static str {\n    \"after-restart-gen1\"\n}\n",
    );
    let t0 = std::time::Instant::now();
    let prepared = restarted_reloader.prepare(&ctx, &plan);
    let staged = match prepared {
        FixHereReloadPrepared::HotReady {
            artifact_path: Some(path),
            ..
        } => path,
        other => panic!("restarted gen 1 expected HotReady, got {other:?}"),
    };
    let (_lib, label) = load_demo_library(&staged);
    let restart_ms = t0.elapsed().as_secs_f64() * 1000.0;
    assert_eq!(label, "after-restart-gen1 / kit-v1");
    assert!(
        restart_ms <= 300.0,
        "expected persisted-plan gen 1 after restart <= 300ms, got {restart_ms:.1}ms"
    );
}

// =================================================================================================
// Test 8: Fast path reports rustc JSON errors accurately and self-heals on missing extern artifact
// =================================================================================================

#[test]
fn e2e_fast_path_reports_rustc_json_errors_and_recovers_from_missing_extern() {
    if !cfg!(unix) {
        return;
    }

    let fx = E2eFixture::new("fast-path-errors");
    let reloader = fx.reloader(true);
    let ctx = FixHereReloadContext {
        scope: FixHereScope::App,
        target_dir: fx.app_repo.clone(),
        base_commit: None,
        changed_files: vec!["src/lib.rs".to_string()],
    };
    let plan = reloader.plan(&ctx);

    // Warm the plan.
    write_source_fresh(
        &fx.app_repo.join("src/lib.rs"),
        "pub fn app_label() -> &'static str {\n    \"ok-v1\"\n}\n",
    );
    assert!(matches!(
        reloader.prepare(&ctx, &plan),
        FixHereReloadPrepared::HotReady { .. }
    ));

    // Introduce a real compile error: direct rustc must attribute it to TargetCheckout cleanly.
    write_source_fresh(
        &fx.app_repo.join("src/lib.rs"),
        "pub fn app_label() -> &'static str {\n    unknown_ident_xyz\n}\n",
    );
    match reloader.prepare(&ctx, &plan) {
        FixHereReloadPrepared::Failed {
            message,
            diagnostics,
            origin,
        } => {
            assert_eq!(origin, BuildErrorOrigin::TargetCheckout);
            assert!(
                message.contains("unknown_ident_xyz")
                    || diagnostics
                        .as_deref()
                        .is_some_and(|d| d.contains("unknown_ident_xyz")),
                "expected error mentioning unknown_ident_xyz, got message={message:?} diag={diagnostics:?}"
            );
        }
        other => panic!("expected Failed on compile error, got {other:?}"),
    }

    // Fix the source, then delete all compiled `.rlib` files in hot_target to simulate a stale
    // external cache; the reloader must transparently fall back to Cargo and recover!
    write_source_fresh(
        &fx.app_repo.join("src/lib.rs"),
        "pub fn app_label() -> &'static str {\n    \"healed-v2\"\n}\n",
    );
    fn remove_rlibs(dir: &Path) {
        if let Ok(entries) = fs::read_dir(dir) {
            for entry in entries.flatten() {
                let p = entry.path();
                if p.is_dir() {
                    remove_rlibs(&p);
                } else if p.extension().and_then(|e| e.to_str()) == Some("rlib") {
                    let _ = fs::remove_file(&p);
                }
            }
        }
    }
    remove_rlibs(&fx.hot_target);

    let staged = match reloader.prepare(&ctx, &plan) {
        FixHereReloadPrepared::HotReady {
            artifact_path: Some(path),
            ..
        } => path,
        other => panic!("expected self-healed HotReady after rlib deletion, got {other:?}"),
    };
    let (_lib, label) = load_demo_library(&staged);
    assert_eq!(label, "healed-v2 / kit-v1");
}

// =================================================================================================
// Test 9: Multi-gen Gedk worktree reload reuses stable `-ok-live` overlay in <= 300ms
// =================================================================================================

#[test]
fn e2e_gedk_multi_gen_reuses_stable_overlay_and_completes_under_300ms() {
    if !cfg!(unix) {
        return;
    }

    let fx = E2eFixture::new("kit-stable-overlay");
    let kit_wt = fx._tmp.path().join("kit-wt");
    git(
        &fx.kit_root,
        &[
            "worktree",
            "add",
            "-b",
            "fix/kit-fast",
            kit_wt.to_string_lossy().as_ref(),
            "HEAD",
        ],
    );

    let reloader = fx.reloader(true).gedk_hot_reload(
        ["crates/gedk/src/"],
        ["crates/gedk-platform/"],
        ["*.md"],
    );

    let kit_ctx = FixHereReloadContext {
        scope: FixHereScope::Gedk,
        target_dir: kit_wt.clone(),
        base_commit: None,
        changed_files: vec!["crates/gedk/src/lib.rs".to_string()],
    };
    let plan = reloader.plan(&kit_ctx);
    assert!(matches!(plan, FixHereApplyPlan::HotReload { .. }));

    let mut best_warm_ms = f64::INFINITY;
    for (idx, tag) in ["kit-g1", "kit-g2", "kit-g3", "kit-g4"].iter().enumerate() {
        write_source_fresh(
            &kit_wt.join("crates/gedk/src/lib.rs"),
            &format!("pub fn kit_banner() -> &'static str {{\n    \"{tag}\"\n}}\n"),
        );
        let t0 = std::time::Instant::now();
        let staged = match reloader.prepare(&kit_ctx, &plan) {
            FixHereReloadPrepared::HotReady {
                artifact_path: Some(path),
                ..
            } => path,
            other => panic!("expected HotReady for {tag}, got {other:?}"),
        };
        let (_lib, label) = load_demo_library(&staged);
        let elapsed_ms = t0.elapsed().as_secs_f64() * 1000.0;
        assert_eq!(label, format!("app-v1 / {tag}"));
        if idx >= 2 {
            best_warm_ms = best_warm_ms.min(elapsed_ms);
        }
    }

    // Only one stable `-ok-live` overlay directory should exist in snap_cache (no `-ok-1`, `-ok-2` churn).
    let overlay_dirs: Vec<String> = fs::read_dir(&fx.snap_cache)
        .expect("read snap_cache")
        .flatten()
        .filter_map(|e| e.file_name().into_string().ok())
        .filter(|name| name.contains("-ok-"))
        .collect();
    assert_eq!(
        overlay_dirs.len(),
        1,
        "expected a single stable -ok-live overlay dir, found: {overlay_dirs:?}"
    );
    assert!(
        overlay_dirs[0].ends_with("-ok-live"),
        "expected -ok-live suffix, got {}",
        overlay_dirs[0]
    );
    assert!(
        best_warm_ms <= 300.0,
        "expected warm Gedk worktree reload <= 300ms, best was {best_warm_ms:.1}ms"
    );
}
