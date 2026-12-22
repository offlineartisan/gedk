//! First-class auto-reload and restart-prompt support for Fix Right Here.
//!
//! When an agent finishes editing an `gedk` application through Fix Right Here, the
//! configured [`FixHereReloader`] inspects the changed files and decides whether they can be
//! hot-reloaded in place ([`FixHereApplyPlan::HotReload`]) or require rebuilding and prompting
//! the user to restart ([`FixHereApplyPlan::RestartRequired`]).
//!
//! [`CargoFixHereReloader`] implements this pattern for Cargo-based applications out of the box,
//! and [`HotLibrary`] provides a pure-Rust dynamic library loader (`dlopen`/`LoadLibraryW`) with
//! unique-path staging so rebuilt shared libraries always load fresh.

use std::collections::BTreeMap;
use std::collections::hash_map::DefaultHasher;
use std::fs;
use std::hash::{Hash, Hasher};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Instant, UNIX_EPOCH};

pub use gedk_platform::hot_reload::{
    HotLibrary, HotModuleAbiError, PLATFORM_BUILD_ID, PLATFORM_RUSTC_VERSION, PLATFORM_SOURCE_HASH,
    allocate_staged_library_paths, hash_platform_source_dir, runtime_platform_build_id,
    runtime_platform_source_hash, runtime_rustc_version, stage_library, verify_hot_module_abi,
};

use super::FixHereScope;
use super::diagnostics::{BuildErrorOrigin, parse_cargo_json_diagnostics};
use super::hot_plan::{
    FastBuildOutcome, HotBuildPlan, capture_plan_from_cargo_output, compute_plan_signature,
    plan_cache_dir_for_build,
};
use super::snapshot::{
    GedkPatchOverride, GedkSnapshot, default_snapshot_cache_dir,
    detect_patch_crates_io_support,
};

/// C-ABI metadata header exported by hot-reloadable UI modules so the host process can verify
/// ABI compatibility (module ABI version, `rustc --version`, and `gedk-platform` build ID)
/// before invoking any Rust-ABI entrypoints across the dylib boundary.
///
/// Strings are stored as `(ptr, len)` UTF-8 byte slices so downstream crates can construct a
/// `const` / `static` header cleanly via [`crate::hot_module_abi_header!`].
#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct HotModuleAbiHeader {
    pub abi_version: u32,
    pub rustc_version_ptr: *const u8,
    pub rustc_version_len: usize,
    pub platform_build_id_ptr: *const u8,
    pub platform_build_id_len: usize,
}

// Safety: pointers reference `'static` UTF-8 string literals embedded in the module's read-only data.
unsafe impl Sync for HotModuleAbiHeader {}
unsafe impl Send for HotModuleAbiHeader {}

impl HotModuleAbiHeader {
    /// Constructs a `const` header from compile-time `rustc` and `gedk-platform` build
    /// identity strings.
    pub const fn new(
        abi_version: u32,
        rustc_version: &'static str,
        platform_build_id: &'static str,
    ) -> Self {
        Self {
            abi_version,
            rustc_version_ptr: rustc_version.as_ptr(),
            rustc_version_len: rustc_version.len(),
            platform_build_id_ptr: platform_build_id.as_ptr(),
            platform_build_id_len: platform_build_id.len(),
        }
    }

    /// Verifies this header against `expected_abi` and the live host's `rustc` version and
    /// `gedk-platform` build ID.
    ///
    /// # Safety
    /// `rustc_version_ptr..+rustc_version_len` and `platform_build_id_ptr..+platform_build_id_len`
    /// must point to valid, readable UTF-8 bytes for the duration of this call (guaranteed when
    /// constructed with [`crate::hot_module_abi_header!`] inside a loaded library).
    pub unsafe fn verify(&self, expected_abi: u32) -> Result<(), HotModuleAbiError> {
        let rustc_version = if self.rustc_version_ptr.is_null() || self.rustc_version_len == 0 {
            ""
        } else {
            let bytes = unsafe {
                std::slice::from_raw_parts(self.rustc_version_ptr, self.rustc_version_len)
            };
            std::str::from_utf8(bytes).unwrap_or("<invalid-utf8>")
        };
        let platform_build_id = if self.platform_build_id_ptr.is_null()
            || self.platform_build_id_len == 0
        {
            ""
        } else {
            let bytes = unsafe {
                std::slice::from_raw_parts(self.platform_build_id_ptr, self.platform_build_id_len)
            };
            std::str::from_utf8(bytes).unwrap_or("<invalid-utf8>")
        };
        verify_hot_module_abi(
            expected_abi,
            self.abi_version,
            rustc_version,
            platform_build_id,
        )
    }
}

/// Facts gathered after an agent turn finishes (or when the user triggers a manual reload).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FixHereReloadContext {
    /// Which checkout the agent worked in (`App` or `Gedk`).
    pub scope: FixHereScope,
    /// Effective checkout directory (worktree path when active, otherwise target checkout root).
    pub target_dir: PathBuf,
    /// `HEAD` commit when the thread started, if known.
    pub base_commit: Option<String>,
    /// Files modified, staged, untracked, or committed since `base_commit`, relative to
    /// `target_dir` with `/` separators.
    pub changed_files: Vec<String>,
}

/// Decision made by [`FixHereReloader::plan`] before running a build.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FixHereApplyPlan {
    /// No code changes need to be applied.
    NoChange,
    /// Changes live inside the hot-reloadable boundary and can apply without restarting.
    HotReload {
        /// Short progress copy shown while building and swapping (e.g. `"Rebuilding UI module…"`).
        summary: String,
    },
    /// Changes touch the host binary, ABI, dependencies, or `gedk`, so a restart is needed.
    RestartRequired {
        /// Plain-language reason displayed in the restart prompt.
        reason: String,
    },
}

/// Result produced off the UI thread by [`FixHereReloader::prepare`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FixHereReloadPrepared {
    /// Nothing needed applying.
    NoChange,
    /// The hot-reloadable module built and staged cleanly; apply it on the UI thread now.
    HotReady {
        /// Path to the staged dynamic library (or other reloadable artifact), when file-based.
        artifact_path: Option<PathBuf>,
        /// Short summary shown in the confirmation toast (e.g. `"Applied live in 1.4s"`).
        summary: String,
    },
    /// A full binary rebuild completed; prompt the user before restarting the app.
    RestartReady {
        /// Why a restart is required.
        reason: String,
        /// Optional build timing or extra context shown beneath the reason.
        detail: Option<String>,
        /// Optional path to the rebuilt binary to pass to the restart handler.
        binary_path: Option<PathBuf>,
    },
    /// Build or staging failed. The running app stays live on the previous good version.
    Failed {
        /// Short, readable failure summary (for example, the first compiler error).
        message: String,
        /// Full compiler/command diagnostics that can be handed back to the agent.
        diagnostics: Option<String>,
        /// Whether the build failure belongs to the target checkout or an external dependency.
        origin: BuildErrorOrigin,
    },
}

/// Result returned on the UI thread by `FixHereConfig::on_hot_reload`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FixHereApplyResult {
    /// The live UI swapped immediately.
    Applied(String),
    /// The live swap detected an ABI/schema mismatch or host requirement; prompt the user to restart.
    RestartRequired {
        reason: String,
        detail: Option<String>,
        binary_path: Option<PathBuf>,
    },
    /// Swapping failed; the previous UI stayed live.
    Failed(String),
}

/// Live lifecycle state of Fix Right Here's post-edit reload / restart flow.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum FixHereReloadState {
    #[default]
    Idle,
    /// Building or staging changes in the background.
    Reloading { summary: String },
    /// Changes were applied live without restarting.
    Reloaded { summary: String },
    /// A rebuild completed and requires restarting the app; waiting for user confirmation.
    RestartPrompt {
        reason: String,
        detail: Option<String>,
        binary_path: Option<PathBuf>,
    },
    /// User confirmed restart and the host is shutting down / re-execing.
    Restarting,
    /// Build or reload failed; the previous app version remains active.
    Failed {
        message: String,
        diagnostics: Option<String>,
        origin: BuildErrorOrigin,
    },
}

impl FixHereReloadState {
    pub fn is_busy(&self) -> bool {
        matches!(self, Self::Reloading { .. } | Self::Restarting)
    }
}

/// Pluggable auto-reload and rebuild strategy for Fix Right Here.
///
/// Both methods run on a background thread and may block on `cargo` or file I/O.
pub trait FixHereReloader: Send + Sync + 'static {
    /// Inspects `ctx` and decides whether to hot-reload immediately or require a restart.
    fn plan(&self, ctx: &FixHereReloadContext) -> FixHereApplyPlan;

    /// Builds and stages the artifact for `plan`.
    fn prepare(&self, ctx: &FixHereReloadContext, plan: &FixHereApplyPlan)
    -> FixHereReloadPrepared;
}

/// Command specification for compiling a hot-reloadable library or full application binary.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CargoBuildSpec {
    /// Executable to run (defaults to `CARGO` env var or `"cargo"`).
    pub program: PathBuf,
    /// Arguments passed to `program`.
    pub args: Vec<String>,
    /// Optional working directory override. Defaults to `ctx.target_dir`.
    pub working_dir: Option<PathBuf>,
    /// Extra environment variables passed to the build command.
    pub env: Vec<(String, String)>,
    /// Output library or binary path produced by the command.
    pub output_path: PathBuf,
}

impl CargoBuildSpec {
    pub fn cargo(args: impl IntoIterator<Item = impl Into<String>>, output_path: PathBuf) -> Self {
        let program = std::env::var_os("CARGO")
            .filter(|v| !v.is_empty())
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from("cargo"));
        Self {
            program,
            args: args.into_iter().map(Into::into).collect(),
            working_dir: None,
            env: Vec::new(),
            output_path,
        }
    }

    pub fn working_dir(mut self, dir: impl Into<PathBuf>) -> Self {
        self.working_dir = Some(dir.into());
        self
    }

    pub fn env(mut self, key: impl Into<String>, value: impl Into<String>) -> Self {
        self.env.push((key.into(), value.into()));
        self
    }
}

/// Standard Cargo-based [`FixHereReloader`] for `gedk` applications.
///
/// When every changed code file falls inside `hot_paths` (and outside `restart_paths`), it runs
/// `hot_build`, stages the compiled shared library to a unique filename, and returns
/// [`FixHereReloadPrepared::HotReady`]. Otherwise it runs `full_build` and returns
/// [`FixHereReloadPrepared::RestartReady`] so Fix Right Here prompts the user to restart.
pub struct CargoFixHereReloader {
    /// Relative path prefixes (with `/` separators) eligible for live hot reload.
    pub hot_paths: Vec<String>,
    /// Relative path prefixes or exact files that always force a restart even if inside `hot_paths`
    /// (for example `app/src/main.rs` or `app/Cargo.toml`).
    pub restart_paths: Vec<String>,
    /// Non-compiled relative prefixes or extensions to ignore when deciding if a build is needed
    /// (defaults to Markdown docs).
    pub ignore_paths: Vec<String>,
    /// Relative path prefixes eligible for live hot reload under `FixHereScope::Gedk`.
    pub gedk_hot_paths: Vec<String>,
    /// Relative path prefixes or exact files under `FixHereScope::Gedk` that always force a
    /// restart even if inside `gedk_hot_paths`.
    pub gedk_restart_paths: Vec<String>,
    /// Non-compiled relative prefixes or extensions to ignore under `FixHereScope::Gedk`
    /// (falls back to default docs ignore rules when empty).
    pub gedk_ignore_paths: Vec<String>,
    /// Optional hot-reload library build command. When `None`, every code change triggers
    /// `RestartRequired`.
    pub hot_build: Option<CargoBuildSpec>,
    /// Full binary rebuild command run when a restart is required.
    pub full_build: CargoBuildSpec,
    /// Directory where hot-reloaded dynamic libraries are copied with unique generation names.
    pub stage_dir: PathBuf,
    /// Whether edits made under `FixHereScope::Gedk` always require a restart (default `true`).
    pub restart_on_gedk: bool,
    /// Local `gedk` (`godot-platform-rs`) checkout root used for snapshot pinning.
    pub gedk_source: Option<PathBuf>,
    /// Optional cache directory for pinned `gedk` source snapshots.
    pub snapshot_cache_dir: Option<PathBuf>,
    /// Whether `App`-scoped hot reloads pin an immutable `gedk` snapshot matched to the
    /// running host's `gedk-platform` build ID.
    pub pin_gedk_snapshot: bool,
    /// Optional isolated Cargo `--target-dir` used for hot-reload builds so they do not contend
    /// with the developer's primary `target/` lock.
    pub hot_target_dir: Option<PathBuf>,
    /// Enables direct `rustc` warm-plan replay with fast hot-compile settings (`opt-level=0`,
    /// `debuginfo=0`, `codegen-units=256`, `incremental`, zero-copy staged linking, and fast ELF
    /// linker auto-selection) so warm hot reloads complete in <= 300ms even for `--release` hosts.
    /// Enabled (`true`) by default.
    pub fast_hot_compile: bool,
    active_gedk_dir: Mutex<Option<(PathBuf, bool)>>,
    hot_plans: Mutex<BTreeMap<String, HotBuildPlan>>,
    hot_build_lock: Mutex<()>,
    patch_support_cache: Mutex<BTreeMap<PathBuf, (FileStamp, bool)>>,
    stage_seq: AtomicU64,
}

impl CargoFixHereReloader {
    /// Creates a reloader for a monolithic binary (always rebuilds and prompts to restart).
    pub fn restart_only(full_build: CargoBuildSpec) -> Self {
        Self {
            hot_paths: Vec::new(),
            restart_paths: Vec::new(),
            ignore_paths: default_ignore_paths(),
            gedk_hot_paths: Vec::new(),
            gedk_restart_paths: Vec::new(),
            gedk_ignore_paths: Vec::new(),
            hot_build: None,
            full_build,
            stage_dir: std::env::temp_dir().join("gedk-hot-reload"),
            restart_on_gedk: true,
            gedk_source: None,
            snapshot_cache_dir: None,
            pin_gedk_snapshot: false,
            hot_target_dir: None,
            fast_hot_compile: true,
            active_gedk_dir: Mutex::new(None),
            hot_plans: Mutex::new(BTreeMap::new()),
            hot_build_lock: Mutex::new(()),
            patch_support_cache: Mutex::new(BTreeMap::new()),
            stage_seq: AtomicU64::new(1),
        }
    }

    /// Creates a reloader with both a hot-reloadable library build and a full-binary fallback.
    pub fn with_hot_reload(
        hot_paths: impl IntoIterator<Item = impl Into<String>>,
        hot_build: CargoBuildSpec,
        full_build: CargoBuildSpec,
    ) -> Self {
        Self {
            hot_paths: hot_paths
                .into_iter()
                .map(|p| normalize_rel_path(&p.into()))
                .collect(),
            restart_paths: Vec::new(),
            ignore_paths: default_ignore_paths(),
            gedk_hot_paths: Vec::new(),
            gedk_restart_paths: Vec::new(),
            gedk_ignore_paths: Vec::new(),
            hot_build: Some(hot_build),
            full_build,
            stage_dir: std::env::temp_dir().join("gedk-hot-reload"),
            restart_on_gedk: true,
            gedk_source: None,
            snapshot_cache_dir: None,
            pin_gedk_snapshot: false,
            hot_target_dir: None,
            fast_hot_compile: true,
            active_gedk_dir: Mutex::new(None),
            hot_plans: Mutex::new(BTreeMap::new()),
            hot_build_lock: Mutex::new(()),
            patch_support_cache: Mutex::new(BTreeMap::new()),
            stage_seq: AtomicU64::new(1),
        }
    }

    pub fn restart_paths(mut self, paths: impl IntoIterator<Item = impl Into<String>>) -> Self {
        self.restart_paths = paths
            .into_iter()
            .map(|p| normalize_rel_path(&p.into()))
            .collect();
        self
    }

    pub fn ignore_paths(mut self, paths: impl IntoIterator<Item = impl Into<String>>) -> Self {
        self.ignore_paths = paths
            .into_iter()
            .map(|p| normalize_rel_path(&p.into()))
            .collect();
        self
    }

    /// Configures per-scope hot-reload path rules for `FixHereScope::Gedk` edits and enables
    /// live hot-reloading for matching `gedk` UI changes.
    pub fn gedk_hot_reload(
        mut self,
        hot_paths: impl IntoIterator<Item = impl Into<String>>,
        restart_paths: impl IntoIterator<Item = impl Into<String>>,
        ignore_paths: impl IntoIterator<Item = impl Into<String>>,
    ) -> Self {
        self.restart_on_gedk = false;
        self.gedk_hot_paths = hot_paths
            .into_iter()
            .map(|p| normalize_rel_path(&p.into()))
            .collect();
        self.gedk_restart_paths = restart_paths
            .into_iter()
            .map(|p| normalize_rel_path(&p.into()))
            .collect();
        self.gedk_ignore_paths = ignore_paths
            .into_iter()
            .map(|p| normalize_rel_path(&p.into()))
            .collect();
        self
    }

    pub fn stage_dir(mut self, dir: impl Into<PathBuf>) -> Self {
        self.stage_dir = dir.into();
        self
    }

    /// Sets the local `gedk` (`godot-platform-rs`) checkout root used for snapshot pinning.
    pub fn gedk_source(mut self, path: impl Into<PathBuf>) -> Self {
        self.gedk_source = Some(path.into());
        self
    }

    /// Overrides the cache directory where pinned `gedk` snapshots are stored.
    pub fn snapshot_cache_dir(mut self, dir: impl Into<PathBuf>) -> Self {
        self.snapshot_cache_dir = Some(dir.into());
        self
    }

    /// Enables or disables pinned `gedk` snapshots for `App`-scoped hot reloads.
    pub fn pin_gedk_snapshot(mut self, enabled: bool) -> Self {
        self.pin_gedk_snapshot = enabled;
        self
    }

    /// Sets an isolated Cargo `--target-dir` for hot-reload builds.
    pub fn hot_target_dir(mut self, dir: impl Into<PathBuf>) -> Self {
        self.hot_target_dir = Some(dir.into());
        self
    }

    /// Enables or disables direct `rustc` warm-plan replay and fast hot-compile flags
    /// (`opt-level=0`, `debuginfo=0`, `codegen-units=256`, `incremental`, zero-copy staged
    /// linking). Enabled (`true`) by default.
    pub fn fast_hot_compile(mut self, enabled: bool) -> Self {
        self.fast_hot_compile = enabled;
        self
    }

    /// Spawns a background thread at app startup to capture the pinned `gedk` snapshot
    /// (when enabled) and pre-warm the hot-reload `HotBuildPlan` + fast incremental cache so
    /// even the first live edit reloads in <= 300ms.
    pub fn warm_hot_reload_in_background(self: &Arc<Self>) {
        let reloader = Arc::clone(self);
        let _ = std::thread::Builder::new()
            .name("gedk-hot-warm".to_string())
            .spawn(move || {
                let snap_override = reloader
                    .ensure_pinned_snapshot()
                    .ok()
                    .flatten()
                    .map(|s| s.patch_override());
                let Some(ref hot_spec) = reloader.hot_build else {
                    return;
                };
                let target_dir = hot_spec
                    .working_dir
                    .clone()
                    .unwrap_or_else(|| PathBuf::from("."));
                let (cwd, args, output_path) = reloader.resolve_spec_for_target(
                    hot_spec,
                    &target_dir,
                    FixHereScope::App,
                    true,
                    snap_override.as_ref(),
                );
                if !is_cargo_program(&hot_spec.program) {
                    return;
                }
                let sig = compute_plan_signature(
                    &cwd,
                    &hot_spec.program,
                    &args,
                    &hot_spec.env,
                    reloader.fast_hot_compile,
                );
                let cache_dir =
                    plan_cache_dir_for_build(&cwd, &args, reloader.hot_target_dir.as_deref());
                let _guard = reloader.hot_build_lock.lock();
                if let Some(existing) = HotBuildPlan::load_from_cache(&cache_dir, &sig) {
                    existing.warm_fast_incremental_cache(&cache_dir, reloader.fast_hot_compile);
                    if let Ok(mut plans) = reloader.hot_plans.lock() {
                        plans.insert(sig, existing);
                    }
                    return;
                }
                let dummy_ctx = FixHereReloadContext {
                    scope: FixHereScope::App,
                    target_dir,
                    base_commit: None,
                    changed_files: Vec::new(),
                };
                if let Ok((_, _, Some(plan))) = reloader.run_cargo_build_and_capture(
                    hot_spec,
                    &dummy_ctx,
                    true,
                    snap_override.as_ref(),
                    &sig,
                    &dummy_ctx.target_dir,
                ) {
                    plan.save_to_cache(&cache_dir);
                    plan.warm_fast_incremental_cache(&cache_dir, reloader.fast_hot_compile);
                    if let Ok(mut plans) = reloader.hot_plans.lock() {
                        plans.insert(sig, plan);
                    }
                    let _ = output_path;
                }
            });
    }

    fn effective_snapshot_cache_dir(&self) -> PathBuf {
        self.snapshot_cache_dir
            .clone()
            .unwrap_or_else(default_snapshot_cache_dir)
    }

    /// Ensures a pinned `gedk` snapshot matching the running host's `gedk-platform`
    /// build identity exists on disk, capturing it from `gedk_source` if needed.
    ///
    /// Returns `Ok(None)` when snapshot pinning is disabled or `gedk_source` is unset.
    pub fn ensure_pinned_snapshot(&self) -> Result<Option<GedkSnapshot>, String> {
        if !self.pin_gedk_snapshot {
            return Ok(None);
        }
        let Some(ref live_root) = self.gedk_source else {
            return Ok(None);
        };
        let cache_dir = self.effective_snapshot_cache_dir();
        GedkSnapshot::capture_if_matching(
            live_root,
            &cache_dir,
            runtime_platform_build_id(),
            Some(runtime_platform_source_hash()),
            hash_platform_source_dir,
        )
        .map(Some)
    }

    /// Spawns a lightweight background thread to capture the pinned `gedk` snapshot early
    /// at app startup while the live `godot-platform-rs` checkout still matches the running host.
    pub fn warm_pinned_snapshot_in_background(self: &Arc<Self>) {
        if !self.pin_gedk_snapshot || self.gedk_source.is_none() {
            return;
        }
        let reloader = Arc::clone(self);
        let _ = std::thread::Builder::new()
            .name("gedk-snapshot-warm".to_string())
            .spawn(move || {
                let _ = reloader.ensure_pinned_snapshot();
            });
    }

    fn is_ignored_in(rules: &[String], path: &str) -> bool {
        let p = normalize_rel_path(path);
        if p.is_empty() {
            return true;
        }
        rules.iter().any(|rule| {
            if let Some(ext) = rule.strip_prefix("*.") {
                p.ends_with(&format!(".{ext}"))
            } else {
                path_matches_rule(&p, rule)
            }
        })
    }

    fn is_ignored(&self, path: &str) -> bool {
        Self::is_ignored_in(&self.ignore_paths, path)
    }

    fn forces_restart_in(restart_rules: &[String], path: &str) -> bool {
        let p = normalize_rel_path(path);
        if p.ends_with("Cargo.toml") || p.ends_with("Cargo.lock") || p.ends_with("build.rs") {
            return true;
        }
        restart_rules.iter().any(|rule| path_matches_rule(&p, rule))
    }

    fn is_hot_path_in(hot_rules: &[String], restart_rules: &[String], path: &str) -> bool {
        let p = normalize_rel_path(path);
        !Self::forces_restart_in(restart_rules, &p)
            && hot_rules.iter().any(|rule| path_matches_rule(&p, rule))
    }

    fn is_hot_path(&self, path: &str) -> bool {
        Self::is_hot_path_in(&self.hot_paths, &self.restart_paths, path)
    }

    pub(crate) fn resolve_spec_for_target(
        &self,
        spec: &CargoBuildSpec,
        target_dir: &Path,
        scope: FixHereScope,
        is_hot_build: bool,
        extra_gedk_override: Option<&GedkPatchOverride>,
    ) -> (PathBuf, Vec<String>, PathBuf) {
        let configured_wd = spec.working_dir.as_deref();
        // Worktree remapping only applies when building an isolated App worktree. For
        // `FixHereScope::Gedk`, `ctx.target_dir` is the `godot-platform-rs` checkout or
        // worktree, so the host app's working directory and `--manifest-path` must stay intact.
        let target_is_distinct = scope == FixHereScope::App
            && target_dir.is_dir()
            && configured_wd.is_some_and(|wd| wd != target_dir);
        let cwd = if target_is_distinct {
            target_dir.to_path_buf()
        } else {
            configured_wd.unwrap_or(target_dir).to_path_buf()
        };

        let remap_path = |path: &Path| -> PathBuf {
            if let (true, Some(wd)) = (target_is_distinct, configured_wd)
                && let Ok(rel) = path.strip_prefix(wd)
            {
                return target_dir.join(rel);
            }
            if path.is_relative() {
                cwd.join(path)
            } else {
                path.to_path_buf()
            }
        };

        let mut args: Vec<String> = if let (true, Some(wd)) = (target_is_distinct, configured_wd) {
            let wd_str = wd.to_string_lossy();
            let target_str = target_dir.to_string_lossy();
            spec.args
                .iter()
                .map(|arg| {
                    if let Some(rest) = arg.strip_prefix(wd_str.as_ref()) {
                        format!("{target_str}{rest}")
                    } else {
                        arg.clone()
                    }
                })
                .collect()
        } else {
            spec.args.clone()
        };

        let mut output_path = remap_path(&spec.output_path);

        if is_hot_build
            && let Some(ref ht) = self.hot_target_dir
            && !args_have_flag(&args, "--target-dir")
        {
            args.push("--target-dir".to_string());
            args.push(ht.to_string_lossy().into_owned());
            let profile = cargo_profile_dir_from_args(&args);
            if let Some(fname) = spec.output_path.file_name() {
                output_path = ht.join(profile).join(fname);
            }
        }

        if let Some(ov) = extra_gedk_override {
            let manifest_path = cargo_manifest_path_from_args(&args, &cwd);
            if self.cached_detect_patch_crates_io_support(&manifest_path) {
                if is_hot_build {
                    args.extend(ov.cargo_config_args_hot_ui());
                } else {
                    args.extend(ov.cargo_config_args());
                }
            }
        }

        (cwd, args, output_path)
    }

    fn cached_detect_patch_crates_io_support(&self, manifest_path: &Path) -> bool {
        let manifest_file = if manifest_path.is_dir() {
            manifest_path.join("Cargo.toml")
        } else {
            manifest_path.to_path_buf()
        };
        let stamp = read_abs_file_stamp(&manifest_file);
        if let Ok(cache) = self.patch_support_cache.lock()
            && let Some((cached_stamp, supported)) = cache.get(&manifest_file)
            && *cached_stamp == stamp
        {
            return *supported;
        }
        let supported = detect_patch_crates_io_support(&manifest_file);
        if let Ok(mut cache) = self.patch_support_cache.lock() {
            cache.insert(manifest_file, (stamp, supported));
        }
        supported
    }

    fn run_build(
        &self,
        spec: &CargoBuildSpec,
        ctx: &FixHereReloadContext,
        is_hot_build: bool,
        extra_gedk_override: Option<&GedkPatchOverride>,
    ) -> Result<(std::time::Duration, PathBuf), (String, String, BuildErrorOrigin)> {
        let (elapsed, output_path, _) = self.run_cargo_build_and_capture(
            spec,
            ctx,
            is_hot_build,
            extra_gedk_override,
            "",
            &ctx.target_dir,
        )?;
        Ok((elapsed, output_path))
    }

    fn run_cargo_build_and_capture(
        &self,
        spec: &CargoBuildSpec,
        ctx: &FixHereReloadContext,
        is_hot_build: bool,
        extra_gedk_override: Option<&GedkPatchOverride>,
        plan_signature: &str,
        diagnostics_target_dir: &Path,
    ) -> Result<
        (std::time::Duration, PathBuf, Option<HotBuildPlan>),
        (String, String, BuildErrorOrigin),
    > {
        let start = Instant::now();
        let (cwd, mut args, output_path) = self.resolve_spec_for_target(
            spec,
            &ctx.target_dir,
            ctx.scope,
            is_hot_build,
            extra_gedk_override,
        );
        maybe_inject_cargo_json_message_format(&spec.program, &mut args);
        let capture_plan =
            is_hot_build && !plan_signature.is_empty() && is_cargo_program(&spec.program);
        if capture_plan {
            maybe_inject_cargo_verbose(&mut args);
        }

        let mut cmd = Command::new(&spec.program);
        cmd.args(&args).current_dir(&cwd);
        // Disable rustc wrappers (e.g. sccache) on hot builds unless explicitly configured in
        // `spec.env`, because incremental hot builds cannot be cached by sccache and pay shell +
        // IPC round-trip latency on every crate.
        if is_hot_build && !spec.env.iter().any(|(k, _)| k == "RUSTC_WRAPPER") {
            cmd.env("RUSTC_WRAPPER", "");
        }
        if is_hot_build && !spec.env.iter().any(|(k, _)| k == "RUSTC_WORKSPACE_WRAPPER") {
            cmd.env("RUSTC_WORKSPACE_WRAPPER", "");
        }
        for (k, v) in &spec.env {
            cmd.env(k, v);
        }
        let out = cmd.output().map_err(|err| {
            let msg = format!("Failed to start {}: {err}", spec.program.display());
            (msg.clone(), msg, BuildErrorOrigin::Unknown)
        })?;
        let stderr = String::from_utf8_lossy(&out.stderr).into_owned();
        let stdout = String::from_utf8_lossy(&out.stdout).into_owned();
        if !out.status.success() {
            let parsed =
                parse_cargo_json_diagnostics(&stdout, &stderr, &cwd, diagnostics_target_dir);
            return Err((parsed.summary, parsed.rendered, parsed.origin));
        }
        let captured = if capture_plan {
            capture_plan_from_cargo_output(
                plan_signature.to_string(),
                &cwd,
                &stdout,
                &stderr,
                &output_path,
            )
        } else {
            None
        };
        Ok((start.elapsed(), output_path, captured))
    }

    /// Runs a hot-reload build using the direct `rustc` warm-plan fast path when available,
    /// falling back transparently to `cargo build -vv` to populate or heal the cached plan.
    fn run_hot_build_and_stage(
        &self,
        hot_spec: &CargoBuildSpec,
        ctx: &FixHereReloadContext,
        extra_gedk_override: Option<&GedkPatchOverride>,
        changed_files_root: &Path,
    ) -> Result<(std::time::Duration, PathBuf), (String, String, BuildErrorOrigin)> {
        let _build_guard = self.hot_build_lock.lock();
        let (cwd, resolved_args, expected_output_path) = self.resolve_spec_for_target(
            hot_spec,
            &ctx.target_dir,
            ctx.scope,
            true,
            extra_gedk_override,
        );

        let is_cargo = is_cargo_program(&hot_spec.program);
        let signature = compute_plan_signature(
            &cwd,
            &hot_spec.program,
            &resolved_args,
            &hot_spec.env,
            self.fast_hot_compile,
        );
        let cache_dir =
            plan_cache_dir_for_build(&cwd, &resolved_args, self.hot_target_dir.as_deref());

        if is_cargo {
            let cached_plan = self
                .hot_plans
                .lock()
                .ok()
                .and_then(|plans| plans.get(&signature).cloned())
                .or_else(|| {
                    let loaded = HotBuildPlan::load_from_cache(&cache_dir, &signature)?;
                    if let Ok(mut plans) = self.hot_plans.lock() {
                        plans.insert(signature.clone(), loaded.clone());
                    }
                    Some(loaded)
                });

            if let Some(plan) = cached_plan {
                let changed_abs = self.resolve_relevant_changed_abs_paths(ctx, changed_files_root);
                let seq = self.stage_seq.fetch_add(1, Ordering::Relaxed);
                match plan.try_execute_fast(
                    &changed_abs,
                    &expected_output_path,
                    &self.stage_dir,
                    seq,
                    &cache_dir,
                    self.fast_hot_compile,
                    changed_files_root,
                ) {
                    FastBuildOutcome::BuiltAndStaged {
                        elapsed,
                        staged_path,
                    } => return Ok((elapsed, staged_path)),
                    FastBuildOutcome::CompileFailed(parsed) => {
                        return Err((parsed.summary, parsed.rendered, parsed.origin));
                    }
                    FastBuildOutcome::PlanMiss => {
                        // Fall through to Cargo below to refresh/merge the plan.
                    }
                }
            }
        }

        match self.run_cargo_build_and_capture(
            hot_spec,
            ctx,
            true,
            extra_gedk_override,
            if is_cargo { &signature } else { "" },
            changed_files_root,
        ) {
            Ok((elapsed, output_path, captured_plan)) => {
                if let Some(new_plan) = captured_plan {
                    let merged = if let Ok(mut plans) = self.hot_plans.lock() {
                        let entry = plans
                            .entry(signature.clone())
                            .or_insert_with(|| new_plan.clone());
                        if entry.signature == new_plan.signature {
                            entry.merge(new_plan);
                        } else {
                            *entry = new_plan;
                        }
                        entry.clone()
                    } else {
                        new_plan
                    };
                    merged.save_to_cache(&cache_dir);
                } else if is_cargo {
                    // If Cargo didn't recompile any crate (e.g. plan was stale), clear any broken
                    // on-disk plan only when an existing plan just missed.
                    if self
                        .hot_plans
                        .lock()
                        .ok()
                        .is_some_and(|p| p.contains_key(&signature))
                    {
                        HotBuildPlan::remove_from_cache(&cache_dir, &signature);
                    }
                }
                let seq = self.stage_seq.fetch_add(1, Ordering::Relaxed);
                match stage_library(&output_path, &self.stage_dir, seq) {
                    Ok(staged) => Ok((elapsed, staged)),
                    Err(err) => Err((err, String::new(), BuildErrorOrigin::Unknown)),
                }
            }
            Err(err) => Err(err),
        }
    }

    fn resolve_relevant_changed_abs_paths(
        &self,
        ctx: &FixHereReloadContext,
        root: &Path,
    ) -> Vec<PathBuf> {
        let fallback_ignore;
        let ignore_rules: &[String] = if ctx.scope == FixHereScope::Gedk {
            if self.gedk_ignore_paths.is_empty() {
                fallback_ignore = default_ignore_paths();
                &fallback_ignore
            } else {
                &self.gedk_ignore_paths
            }
        } else {
            &self.ignore_paths
        };

        ctx.changed_files
            .iter()
            .filter(|rel| !Self::is_ignored_in(ignore_rules, rel))
            .map(|rel| root.join(normalize_rel_path(rel)))
            .collect()
    }

    fn active_gedk_override(&self) -> Option<GedkPatchOverride> {
        let (dir, is_managed_snapshot) = self.active_gedk_dir.lock().ok()?.clone()?;
        if !dir.is_dir() {
            return None;
        }
        if !is_managed_snapshot {
            let platform_dir = dir.join("crates/gedk-platform");
            if platform_dir.is_dir()
                && hash_platform_source_dir(&platform_dir).ok().as_deref()
                    != Some(runtime_platform_source_hash())
            {
                return None;
            }
        }
        Some(GedkPatchOverride::new(dir))
    }
}

impl FixHereReloader for CargoFixHereReloader {
    fn plan(&self, ctx: &FixHereReloadContext) -> FixHereApplyPlan {
        if ctx.changed_files.is_empty() {
            return FixHereApplyPlan::NoChange;
        }

        if ctx.scope == FixHereScope::Gedk {
            let fallback_ignore;
            let ignore_rules: &[String] = if self.gedk_ignore_paths.is_empty() {
                fallback_ignore = default_ignore_paths();
                &fallback_ignore
            } else {
                &self.gedk_ignore_paths
            };
            let relevant: Vec<&str> = ctx
                .changed_files
                .iter()
                .map(String::as_str)
                .filter(|p| !Self::is_ignored_in(ignore_rules, p))
                .collect();
            if relevant.is_empty() {
                return FixHereApplyPlan::NoChange;
            }
            if self.restart_on_gedk
                || self.hot_build.is_none()
                || self.gedk_hot_paths.is_empty()
            {
                return FixHereApplyPlan::RestartRequired {
                    reason: "gedk toolkit source changed; restart is required to load the rebuilt app."
                        .to_string(),
                };
            }
            let non_hot: Vec<&str> = relevant
                .iter()
                .copied()
                .filter(|p| {
                    !Self::is_hot_path_in(
                        &self.gedk_hot_paths,
                        &self.gedk_restart_paths,
                        p,
                    )
                })
                .collect();
            if !non_hot.is_empty() {
                let sample = if non_hot.len() == 1 {
                    non_hot[0].to_string()
                } else {
                    format!("{} (+{} more)", non_hot[0], non_hot.len() - 1)
                };
                return FixHereApplyPlan::RestartRequired {
                    reason: format!(
                        "Changed {sample} outside the live-reloadable gedk UI module."
                    ),
                };
            }
            return FixHereApplyPlan::HotReload {
                summary: "Rebuilding gedk UI module…".to_string(),
            };
        }

        let relevant: Vec<&str> = ctx
            .changed_files
            .iter()
            .map(String::as_str)
            .filter(|p| !self.is_ignored(p))
            .collect();
        if relevant.is_empty() {
            return FixHereApplyPlan::NoChange;
        }
        if self.hot_build.is_none() || self.hot_paths.is_empty() {
            return FixHereApplyPlan::RestartRequired {
                reason: "Application binary was modified and needs a restart to apply changes."
                    .to_string(),
            };
        }
        let non_hot: Vec<&str> = relevant
            .iter()
            .copied()
            .filter(|p| !self.is_hot_path(p))
            .collect();
        if !non_hot.is_empty() {
            let sample = if non_hot.len() == 1 {
                non_hot[0].to_string()
            } else {
                format!("{} (+{} more)", non_hot[0], non_hot.len() - 1)
            };
            return FixHereApplyPlan::RestartRequired {
                reason: format!("Changed {sample} outside the live-reloadable UI module."),
            };
        }
        FixHereApplyPlan::HotReload {
            summary: "Rebuilding UI module…".to_string(),
        }
    }

    fn prepare(
        &self,
        ctx: &FixHereReloadContext,
        plan: &FixHereApplyPlan,
    ) -> FixHereReloadPrepared {
        match plan {
            FixHereApplyPlan::NoChange => FixHereReloadPrepared::NoChange,
            FixHereApplyPlan::HotReload { .. } => {
                let Some(ref hot_spec) = self.hot_build else {
                    return FixHereReloadPrepared::Failed {
                        message: "Hot reload build is not configured.".to_string(),
                        diagnostics: None,
                        origin: BuildErrorOrigin::Unknown,
                    };
                };

                match ctx.scope {
                    FixHereScope::App => {
                        let patch_override =
                            if let Some(active) = self.active_gedk_override() {
                                Some(active)
                            } else if self.pin_gedk_snapshot {
                                match self.ensure_pinned_snapshot() {
                                    Ok(snap) => snap.map(|s| s.patch_override()),
                                    Err(err) => {
                                        let sample_file = self
                                            .gedk_source
                                            .as_ref()
                                            .map(|root| root.join("crates/gedk-platform"))
                                            .unwrap_or_else(|| {
                                                PathBuf::from("crates/gedk-platform")
                                            });
                                        return FixHereReloadPrepared::Failed {
                                            message: err,
                                            diagnostics: None,
                                            origin: BuildErrorOrigin::ExternalDependency {
                                                crate_root: self.gedk_source.clone(),
                                                sample_file,
                                            },
                                        };
                                    }
                                }
                            } else {
                                None
                            };

                        match self.run_hot_build_and_stage(
                            hot_spec,
                            ctx,
                            patch_override.as_ref(),
                            &ctx.target_dir,
                        ) {
                            Ok((elapsed, staged)) => FixHereReloadPrepared::HotReady {
                                artifact_path: Some(staged),
                                summary: format!(
                                    "Applied live in {}",
                                    format_reload_duration(elapsed)
                                ),
                            },
                            Err((message, diagnostics, origin)) => FixHereReloadPrepared::Failed {
                                message,
                                diagnostics: (!diagnostics.is_empty()).then_some(diagnostics),
                                origin,
                            },
                        }
                    }
                    FixHereScope::Gedk => {
                        let full_ov = GedkPatchOverride::new(&ctx.target_dir);
                        let platform_dir = ctx.target_dir.join("crates/gedk-platform");
                        if platform_dir.is_dir()
                            && let Ok(actual_hash) = hash_platform_source_dir(&platform_dir)
                            && actual_hash != runtime_platform_source_hash()
                        {
                            let reason =
                                "gedk-platform changed since startup; restart is required."
                                    .to_string();
                            return match self.run_build(
                                &self.full_build,
                                ctx,
                                false,
                                Some(&full_ov),
                            ) {
                                Ok((elapsed, output_path)) => FixHereReloadPrepared::RestartReady {
                                    reason,
                                    detail: Some(format!(
                                        "Rebuilt in {}",
                                        format_reload_duration(elapsed)
                                    )),
                                    binary_path: Some(output_path),
                                },
                                Err((message, diagnostics, origin)) => {
                                    FixHereReloadPrepared::Failed {
                                        message,
                                        diagnostics: Some(diagnostics),
                                        origin,
                                    }
                                }
                            };
                        }

                        // Maintain a stable per-build-ID live overlay snapshot (`-ok-live`) with
                        // its `gedk-platform` path rewritten to the host's canonical
                        // `gedk_source` so `rustc` preserves the exact platform symbol
                        // mangling hash (`Cs...`) AND keeps 100% of its incremental compilation
                        // cache and warm `HotBuildPlan` across successive `Gedk` edits.
                        let overlay_id = format!("{}-ok-live", runtime_platform_build_id());
                        let cache_dir = self.effective_snapshot_cache_dir();
                        let prepared_snap =
                            GedkSnapshot::sync_live_overlay_with_platform_origin(
                                &ctx.target_dir,
                                self.gedk_source.as_deref(),
                                &cache_dir,
                                &overlay_id,
                                &ctx.changed_files,
                                None,
                                hash_platform_source_dir,
                            )
                            .ok();
                        let hot_ov = prepared_snap
                            .as_ref()
                            .map(|s| s.patch_override())
                            .unwrap_or_else(|| GedkPatchOverride::new(&ctx.target_dir));
                        let changed_root = prepared_snap
                            .as_ref()
                            .map(|s| s.snapshot_dir.as_path())
                            .unwrap_or(&ctx.target_dir);

                        match self.run_hot_build_and_stage(
                            hot_spec,
                            ctx,
                            Some(&hot_ov),
                            changed_root,
                        ) {
                            Ok((elapsed, staged)) => {
                                if self.pin_gedk_snapshot
                                    && let Some(snap) = prepared_snap
                                    && let Ok(mut guard) = self.active_gedk_dir.lock()
                                {
                                    *guard = Some((snap.snapshot_dir, true));
                                } else if !self.pin_gedk_snapshot
                                    && let Ok(mut guard) = self.active_gedk_dir.lock()
                                {
                                    *guard = Some((ctx.target_dir.clone(), false));
                                }
                                FixHereReloadPrepared::HotReady {
                                    artifact_path: Some(staged),
                                    summary: format!(
                                        "Applied live in {}",
                                        format_reload_duration(elapsed)
                                    ),
                                }
                            }
                            Err((message, diagnostics, origin)) => FixHereReloadPrepared::Failed {
                                message,
                                diagnostics: (!diagnostics.is_empty()).then_some(diagnostics),
                                origin,
                            },
                        }
                    }
                }
            }
            FixHereApplyPlan::RestartRequired { reason } => {
                let ov = (ctx.scope == FixHereScope::Gedk)
                    .then(|| GedkPatchOverride::new(&ctx.target_dir));
                match self.run_build(&self.full_build, ctx, false, ov.as_ref()) {
                    Ok((elapsed, output_path)) => FixHereReloadPrepared::RestartReady {
                        reason: reason.clone(),
                        detail: Some(format!("Rebuilt in {:.1}s", elapsed.as_secs_f32())),
                        binary_path: Some(output_path),
                    },
                    Err((message, diagnostics, origin)) => FixHereReloadPrepared::Failed {
                        message,
                        diagnostics: Some(diagnostics),
                        origin,
                    },
                }
            }
        }
    }
}

fn args_have_flag(args: &[String], flag: &str) -> bool {
    let prefix = format!("{flag}=");
    args.iter().any(|a| a == flag || a.starts_with(&prefix))
}

fn cargo_profile_dir_from_args(args: &[String]) -> &str {
    let mut iter = args.iter();
    while let Some(arg) = iter.next() {
        if arg == "--" {
            break;
        }
        if let Some(profile) = arg.strip_prefix("--profile=") {
            return if profile == "dev" { "debug" } else { profile };
        }
        if arg == "--profile"
            && let Some(profile) = iter.next()
        {
            return if profile == "dev" {
                "debug"
            } else {
                profile.as_str()
            };
        }
        if arg == "--release" || arg == "-r" {
            return "release";
        }
    }
    "debug"
}

fn cargo_manifest_path_from_args(args: &[String], cwd: &Path) -> PathBuf {
    let mut iter = args.iter();
    while let Some(arg) = iter.next() {
        if arg == "--" {
            break;
        }
        if let Some(val) = arg.strip_prefix("--manifest-path=") {
            let p = Path::new(val);
            return if p.is_relative() {
                cwd.join(p)
            } else {
                p.to_path_buf()
            };
        }
        if arg == "--manifest-path"
            && let Some(val) = iter.next()
        {
            let p = Path::new(val);
            return if p.is_relative() {
                cwd.join(p)
            } else {
                p.to_path_buf()
            };
        }
    }
    cwd.join("Cargo.toml")
}

fn is_cargo_program(program: &Path) -> bool {
    program
        .file_name()
        .and_then(|s| s.to_str())
        .is_some_and(|name| {
            name.eq_ignore_ascii_case("cargo") || name.eq_ignore_ascii_case("cargo.exe")
        })
}

fn format_reload_duration(elapsed: std::time::Duration) -> String {
    if elapsed.as_secs() == 0 {
        format!("{}ms", elapsed.as_millis())
    } else {
        format!("{:.1}s", elapsed.as_secs_f32())
    }
}

fn maybe_inject_cargo_json_message_format(program: &Path, args: &mut Vec<String>) {
    if !is_cargo_program(program) || args_have_flag(args, "--message-format") {
        return;
    }
    let sep_idx = args.iter().position(|a| a == "--");
    let cargo_args = match sep_idx {
        Some(idx) => &args[..idx],
        None => &args[..],
    };
    let has_build_or_check = cargo_args.iter().any(|a| a == "build" || a == "check");
    if !has_build_or_check {
        return;
    }
    let flag = "--message-format=json".to_string();
    match sep_idx {
        Some(idx) => args.insert(idx, flag),
        None => args.push(flag),
    }
}

fn maybe_inject_cargo_verbose(args: &mut Vec<String>) {
    let sep_idx = args.iter().position(|a| a == "--");
    let cargo_args = match sep_idx {
        Some(idx) => &args[..idx],
        None => &args[..],
    };
    let has_build = cargo_args.iter().any(|a| a == "build");
    let has_verbosity = cargo_args
        .iter()
        .any(|a| matches!(a.as_str(), "-v" | "-vv" | "--verbose" | "-q" | "--quiet"));
    if !has_build || has_verbosity {
        return;
    }
    let flag = "-vv".to_string();
    match sep_idx {
        Some(idx) => args.insert(idx, flag),
        None => args.push(flag),
    }
}

fn default_ignore_paths() -> Vec<String> {
    vec![
        "*.md".to_string(),
        "docs/".to_string(),
        ".agents/".to_string(),
    ]
}

fn normalize_rel_path(path: &str) -> String {
    path.trim()
        .replace('\\', "/")
        .trim_start_matches("./")
        .to_string()
}

fn path_matches_rule(path: &str, rule: &str) -> bool {
    let rule = normalize_rel_path(rule);
    if rule.is_empty() {
        return false;
    }
    if rule.ends_with('/') {
        path.starts_with(&rule)
    } else {
        path == rule || path.starts_with(&format!("{rule}/"))
    }
}

/// Extracts a concise compiler error summary from `cargo` output.
pub fn extract_cargo_error_summary(output: &str) -> String {
    for line in output.lines() {
        let trimmed = line.trim();
        if trimmed.starts_with("error[") || trimmed.starts_with("error:") {
            return trimmed.chars().take(180).collect();
        }
    }
    output
        .lines()
        .rev()
        .map(str::trim)
        .find(|line| !line.is_empty())
        .map(|line| line.chars().take(180).collect())
        .unwrap_or_else(|| "Build failed.".to_string())
}

/// Metadata stamp for one file (`(byte_len, modified_unix_nanos)`), or `None` when absent.
pub type FileStamp = Option<(u64, u128)>;

/// Snapshot of pre-existing dirty working-tree files captured when a Fix Right Here session starts
/// or after a reload applies, so untouched pre-existing edits never poison [`FixHereReloader::plan`]
/// into forcing an unnecessary restart.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct WorkspaceBaseline {
    pub head_commit: Option<String>,
    pub dirty_stamps: BTreeMap<String, FileStamp>,
}

pub(crate) fn read_file_stamp(dir: &Path, rel: &str) -> FileStamp {
    read_abs_file_stamp(&dir.join(rel))
}

fn read_abs_file_stamp(path: &Path) -> FileStamp {
    let meta = fs::metadata(path).ok()?;
    let mtime = meta
        .modified()
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    Some((meta.len(), mtime))
}

fn collect_dirty_files(dir: &Path) -> Vec<String> {
    let mut files = Vec::new();
    if let Ok(out) = Command::new("git")
        .args(["status", "--porcelain", "-uall"])
        .current_dir(dir)
        .output()
        && out.status.success()
    {
        let text = String::from_utf8_lossy(&out.stdout);
        for line in text.lines() {
            if line.len() < 4 {
                continue;
            }
            let raw = line[3..].trim();
            let path = raw
                .rsplit_once(" -> ")
                .map(|(_, dest)| dest)
                .unwrap_or(raw)
                .trim_matches('"');
            let normalized = normalize_rel_path(path);
            if !normalized.is_empty() {
                files.push(normalized);
            }
        }
    }
    files.sort();
    files.dedup();
    files
}

fn collect_committed_files_since(
    dir: &Path,
    base_commit: Option<&str>,
    current_head: Option<&str>,
) -> Vec<String> {
    let mut files = Vec::new();
    let Some(base) = base_commit.filter(|s| !s.trim().is_empty()) else {
        return files;
    };
    // Skip spawning `git diff` completely when HEAD has not moved since `base`.
    if current_head.is_some_and(|head| head == base) {
        return files;
    }
    if let Ok(out) = Command::new("git")
        .args(["diff", "--name-only", base, "HEAD"])
        .current_dir(dir)
        .output()
        && out.status.success()
    {
        let text = String::from_utf8_lossy(&out.stdout);
        for line in text.lines() {
            let normalized = normalize_rel_path(line);
            if !normalized.is_empty() {
                files.push(normalized);
            }
        }
    }
    files.sort();
    files.dedup();
    files
}

/// Resolves the current `HEAD` commit hash in `dir` directly from `.git/HEAD` (handling standard
/// repositories, linked git worktrees, loose refs, and `packed-refs`) without spawning `git`,
/// falling back to `git rev-parse HEAD` only for exotic setups.
pub(crate) fn current_head_commit(dir: &Path) -> Option<String> {
    if let Some(sha) = read_git_head_fast(dir) {
        return Some(sha);
    }
    let out = Command::new("git")
        .args(["rev-parse", "HEAD"])
        .current_dir(dir)
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    let sha = String::from_utf8_lossy(&out.stdout).trim().to_string();
    (!sha.is_empty()).then_some(sha)
}

fn read_git_head_fast(start_dir: &Path) -> Option<String> {
    let git_dir = resolve_git_dir(start_dir)?;
    let head_raw = fs::read_to_string(git_dir.join("HEAD")).ok()?;
    let head = head_raw.trim();
    if let Some(ref_name) = head.strip_prefix("ref:") {
        let ref_name = ref_name.trim();
        let common_dir = resolve_git_common_dir(&git_dir);
        for base in [&git_dir, &common_dir] {
            let ref_path = base.join(ref_name);
            if let Ok(raw) = fs::read_to_string(&ref_path) {
                let sha = raw.trim();
                if is_git_object_id(sha) {
                    return Some(sha.to_string());
                }
            }
        }
        // Check `packed-refs` in the common git dir.
        if let Ok(packed) = fs::read_to_string(common_dir.join("packed-refs")) {
            for line in packed.lines() {
                let trimmed = line.trim();
                if trimmed.is_empty() || trimmed.starts_with('#') || trimmed.starts_with('^') {
                    continue;
                }
                if let Some((sha, name)) = trimmed.split_once(' ')
                    && name.trim() == ref_name
                    && is_git_object_id(sha)
                {
                    return Some(sha.to_string());
                }
            }
        }
        None
    } else if is_git_object_id(head) {
        Some(head.to_string())
    } else {
        None
    }
}

fn resolve_git_dir(start_dir: &Path) -> Option<PathBuf> {
    let mut cur = Some(start_dir);
    for _ in 0..16 {
        let dir = cur?;
        let dot_git = dir.join(".git");
        if dot_git.is_dir() {
            return Some(dot_git);
        }
        if dot_git.is_file() {
            let text = fs::read_to_string(&dot_git).ok()?;
            let raw = text.trim().strip_prefix("gitdir:")?.trim();
            let p = Path::new(raw);
            return Some(if p.is_relative() {
                dir.join(p)
            } else {
                p.to_path_buf()
            });
        }
        cur = dir.parent();
    }
    None
}

fn resolve_git_common_dir(git_dir: &Path) -> PathBuf {
    if let Ok(raw) = fs::read_to_string(git_dir.join("commondir")) {
        let trimmed = raw.trim();
        if !trimmed.is_empty() {
            let p = Path::new(trimmed);
            return if p.is_relative() {
                git_dir.join(p)
            } else {
                p.to_path_buf()
            };
        }
    }
    git_dir.to_path_buf()
}

fn is_git_object_id(s: &str) -> bool {
    (s.len() == 40 || s.len() == 64) && s.bytes().all(|b| b.is_ascii_hexdigit())
}

/// Captures the current `HEAD` and per-file `(size, mtime)` stamps of all dirty files in `dir`.
pub fn capture_workspace_baseline(dir: &Path) -> WorkspaceBaseline {
    let head_commit = current_head_commit(dir);
    let mut dirty_stamps = BTreeMap::new();
    for rel in collect_dirty_files(dir) {
        dirty_stamps.insert(rel.clone(), read_file_stamp(dir, &rel));
    }
    WorkspaceBaseline {
        head_commit,
        dirty_stamps,
    }
}

/// Collects changed file paths (relative to `dir`, `/` separated) from git working tree +
/// commits since `base_commit`.
pub fn collect_changed_files(dir: &Path, base_commit: Option<&str>) -> Vec<String> {
    let head = current_head_commit(dir);
    let mut files = collect_dirty_files(dir);
    files.extend(collect_committed_files_since(
        dir,
        base_commit,
        head.as_deref(),
    ));
    files.sort();
    files.dedup();
    files
}

/// Collects files modified since `baseline` (plus any files committed since `base_commit`).
///
/// Pre-existing dirty working-tree files whose `(size, mtime)` still exactly match `baseline`
/// are excluded so unrelated dirty files don't falsely force a restart or trigger spurious reloads.
pub fn collect_changed_files_since_baseline(
    dir: &Path,
    base_commit: Option<&str>,
    baseline: Option<&WorkspaceBaseline>,
) -> Vec<String> {
    let Some(base) = baseline else {
        return collect_changed_files(dir, base_commit);
    };
    let head = current_head_commit(dir);
    // Prefer the baseline's recorded HEAD so already-applied commits don't re-trigger restarts
    // or spurious reloads on later turns.
    let effective_base_commit = base.head_commit.as_deref().or(base_commit);
    let mut files = collect_committed_files_since(dir, effective_base_commit, head.as_deref());
    let dirty_now = collect_dirty_files(dir);
    for rel in &dirty_now {
        let now_stamp = read_file_stamp(dir, rel);
        let unchanged_from_baseline = base
            .dirty_stamps
            .get(rel)
            .is_some_and(|prev_stamp| *prev_stamp == now_stamp);
        if !unchanged_from_baseline {
            files.push(rel.clone());
        }
    }
    // Also detect files that were dirty at baseline and later reverted/cleaned.
    for rel in base.dirty_stamps.keys() {
        if dirty_now.binary_search(rel).is_err() {
            files.push(rel.clone());
        }
    }
    files.sort();
    files.dedup();
    files
}

/// Computes a fast content/metadata fingerprint of `changed_files` + `HEAD` in `dir`, so Fix
/// Right Here triggers reload once per distinct set of edits and re-triggers on any follow-up edit.
pub fn compute_change_fingerprint(dir: &Path, changed_files: &[String]) -> u64 {
    let head = current_head_commit(dir);
    compute_change_fingerprint_with_head(dir, head.as_deref(), changed_files)
}

pub(crate) fn compute_change_fingerprint_with_head(
    dir: &Path,
    head: Option<&str>,
    changed_files: &[String],
) -> u64 {
    let mut hasher = DefaultHasher::new();
    if let Some(sha) = head {
        sha.as_bytes().hash(&mut hasher);
    }
    for rel in changed_files {
        rel.hash(&mut hasher);
        if let Some((len, mtime_nanos)) = read_file_stamp(dir, rel) {
            len.hash(&mut hasher);
            mtime_nanos.hash(&mut hasher);
        }
    }
    hasher.finish()
}
