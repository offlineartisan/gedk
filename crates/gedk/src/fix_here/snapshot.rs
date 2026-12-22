//! Pinned `gedk` source snapshots and Cargo `[patch.crates-io]` CLI overrides.
//!
//! During Fix Right Here hot reloads, two distinct failure modes arise if builds read a live
//! mutable `godot-platform-rs` checkout directly:
//!
//! 1. In `App`-scoped reloads, concurrent edits in the developer's live `gedk` checkout can
//!    break the hot-reload compile or drift the platform ABI out from under the running host.
//! 2. In `Gedk`-scoped reloads, compiling against an isolated `godot-platform-rs` worktree
//!    would otherwise require mutating the host application's `Cargo.toml` or `Cargo.lock`.
//!
//! This module solves both by:
//! - Capturing a minimal, self-contained copy of the `gedk` workspace crates under a cache
//!   directory keyed by the running host's `build_id` ([`GedkSnapshot`]), gated on a
//!   platform source-hash check so a mismatched ABI is never pinned.
//! - Generating Cargo `--config patch.crates-io.<crate>.path="..."` flags
//!   ([`GedkPatchOverride`]) that redirect Cargo at either a pinned snapshot or an isolated
//!   worktree without touching tracked manifest files.

use std::ffi::OsStr;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, SystemTime};

/// Crates inside a `godot-platform-rs` workspace that can be overridden via Cargo
/// `--config patch.crates-io.<crate>.path="..."` arguments.
pub const GEDK_PATCH_CRATES: &[(&str, &str)] = &[
    ("gedk", "crates/gedk"),
    ("gedk-platform", "crates/gedk-platform"),
    ("gedk-platform-dylib", "crates/gedk-platform-dylib"),
];

/// Marker file written once a snapshot staging directory is complete and ready to rename into place.
const SNAPSHOT_COMPLETE_MARKER: &str = ".gedk-snapshot-complete";

/// Format prefix written into [`SNAPSHOT_COMPLETE_MARKER`] so snapshots predating
/// host-canonical `gedk-platform` path rewriting are automatically recaptured.
const SNAPSHOT_MARKER_PREFIX: &str = "v2:";

/// Origin file recording the live `gedk` checkout path a snapshot was captured from, so
/// hot-reloaded `cdylib`s compiled against a snapshot still resolve
/// `default_gedk_source_dir` back to the real git checkout instead of the read-only snapshot.
const SNAPSHOT_ORIGIN_FILE: &str = ".gedk-origin";

/// File inside a live overlay snapshot recording the last synced `live_root` path so switching
/// between different `gedk` worktrees triggers a full incremental diff instead of only
/// applying `changed_files`.
const SNAPSHOT_LIVE_SOURCE_FILE: &str = ".gedk-live-source";

/// Prefix for temporary snapshot staging directories inside the snapshot cache.
const STAGING_DIR_PREFIX: &str = ".tmp-";

/// Stale staging directories older than this threshold are removed during snapshot pruning.
const STALE_STAGING_MAX_AGE: Duration = Duration::from_secs(3600);

/// Default maximum number of complete snapshots retained per cache directory.
const DEFAULT_MAX_COMPLETE_SNAPSHOTS: usize = 3;

/// Maximum directory recursion depth when copying crate source trees into a snapshot.
const MAX_COPY_DEPTH: usize = 32;

/// Subdirectories skipped when copying crate contents into a snapshot.
const SKIPPED_DIR_NAMES: &[&str] = &["target", ".git", "tests", "examples", "benches"];

/// Process-local sequence counter for unique temporary staging directory names.
static SNAPSHOT_TMP_SEQ: AtomicU64 = AtomicU64::new(1);

/// Cargo `--config patch.crates-io.*` override pointing at a `godot-platform-rs` root directory.
///
/// The root may be either an immutable pinned snapshot created by [`GedkSnapshot`] or an
/// isolated `godot-platform-rs` worktree used during an `Gedk`-scoped Fix Right Here turn.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GedkPatchOverride {
    /// Root directory of the `godot-platform-rs` checkout or pinned snapshot.
    pub root_dir: PathBuf,
}

impl GedkPatchOverride {
    /// Creates an override rooted at `root_dir`.
    pub fn new(root_dir: impl Into<PathBuf>) -> Self {
        Self {
            root_dir: root_dir.into(),
        }
    }

    /// Builds Cargo CLI `--config` argument pairs redirecting ONLY `gedk` (the hot-reloadable
    /// UI crate) to `<root_dir>/crates/gedk`.
    ///
    /// Crucially, `gedk-platform` and `gedk-platform-dylib` are **never** redirected
    /// during a live hot reload: Cargo hashes each crate's source path into `rustc`'s `-C metadata`
    /// symbol disambiguator (`Cs...`), so redirecting `gedk-platform` to a different path
    /// would change every mangled symbol name and cause `dlopen` to fail with `undefined symbol`
    /// against the host's already-mapped `libgedk_platform_dylib.so`.
    pub fn cargo_config_args_hot_ui(&self) -> Vec<String> {
        let crate_dir = self.root_dir.join("crates/gedk");
        if !crate_dir.join("Cargo.toml").is_file() {
            return Vec::new();
        }
        let escaped = escape_toml_basic_string(&crate_dir.to_string_lossy());
        vec![
            "--config".to_string(),
            format!("patch.crates-io.gedk.path=\"{escaped}\""),
        ]
    }

    /// Builds Cargo CLI `--config` argument pairs redirecting each present `gedk` crate in
    /// [`GEDK_PATCH_CRATES`] to its path under [`Self::root_dir`].
    ///
    /// Use this for full binary + dylib rebuilds (`RestartRequired`), where both host and dylib
    /// are compiled together from [`Self::root_dir`]. For live hot reloads, use
    /// [`Self::cargo_config_args_hot_ui`].
    pub fn cargo_config_args(&self) -> Vec<String> {
        let mut args = Vec::new();
        for &(crate_name, rel_path) in GEDK_PATCH_CRATES {
            let crate_dir = self.root_dir.join(rel_path);
            if !crate_dir.join("Cargo.toml").is_file() {
                continue;
            }
            let escaped = escape_toml_basic_string(&crate_dir.to_string_lossy());
            args.push("--config".to_string());
            args.push(format!("patch.crates-io.{crate_name}.path=\"{escaped}\""));
        }
        args
    }
}

/// Returns the default directory for storing pinned `gedk` source snapshots.
///
/// Resolution order:
/// 1. `$XDG_CACHE_HOME/gedk/snapshots`
/// 2. `$HOME/.cache/gedk/snapshots`
/// 3. `std::env::temp_dir().join("gedk-snapshots")`
pub fn default_snapshot_cache_dir() -> PathBuf {
    resolve_snapshot_cache_dir(
        std::env::var_os("XDG_CACHE_HOME").as_deref(),
        std::env::var_os("HOME").as_deref(),
        &std::env::temp_dir(),
    )
}

/// Returns an isolated Cargo `target` directory for Fix Right Here hot-reload builds of `app_name`.
///
/// Keeping hot-reload build artifacts in their own cache directory avoids contending with a
/// developer's concurrent `cargo test` or `cargo check` lock on the project's primary `target/`.
///
/// Resolution order:
/// 1. `$XDG_CACHE_HOME/gedk/hot-target/<sanitized_app_name>`
/// 2. `$HOME/.cache/gedk/hot-target/<sanitized_app_name>`
/// 3. `std::env::temp_dir().join("gedk-hot-target").join(<sanitized_app_name>)`
pub fn default_hot_target_dir(app_name: &str) -> PathBuf {
    resolve_hot_target_dir(
        app_name,
        std::env::var_os("XDG_CACHE_HOME").as_deref(),
        std::env::var_os("HOME").as_deref(),
        &std::env::temp_dir(),
    )
}

fn resolve_snapshot_cache_dir(
    xdg_cache_home: Option<&OsStr>,
    home: Option<&OsStr>,
    temp_dir: &Path,
) -> PathBuf {
    if let Some(base) = cache_base_dir(xdg_cache_home, home) {
        base.join("snapshots")
    } else {
        temp_dir.join("gedk-snapshots")
    }
}

fn resolve_hot_target_dir(
    app_name: &str,
    xdg_cache_home: Option<&OsStr>,
    home: Option<&OsStr>,
    temp_dir: &Path,
) -> PathBuf {
    let sanitized = sanitize_id(app_name);
    if let Some(base) = cache_base_dir(xdg_cache_home, home) {
        base.join("hot-target").join(sanitized)
    } else {
        temp_dir.join("gedk-hot-target").join(sanitized)
    }
}

fn cache_base_dir(xdg_cache_home: Option<&OsStr>, home: Option<&OsStr>) -> Option<PathBuf> {
    if let Some(xdg) = xdg_cache_home.filter(|v| !v.is_empty()) {
        return Some(PathBuf::from(xdg).join("gedk"));
    }
    if let Some(home_dir) = home.filter(|v| !v.is_empty()) {
        return Some(PathBuf::from(home_dir).join(".cache").join("gedk"));
    }
    None
}

/// An immutable, self-contained copy of the `gedk` workspace crates pinned for a host build.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GedkSnapshot {
    /// Host build identifier this snapshot is keyed to.
    pub build_id: String,
    /// Directory containing the pinned snapshot root (with `Cargo.toml` and `crates/`).
    pub snapshot_dir: PathBuf,
}

impl GedkSnapshot {
    /// Returns `true` when `dir` contains a completed v2 snapshot with its marker file and core
    /// crate manifests (`crates/gedk/Cargo.toml` and `crates/gedk-platform/Cargo.toml`).
    pub fn is_complete(dir: &Path) -> bool {
        let marker_ok = fs::read_to_string(dir.join(SNAPSHOT_COMPLETE_MARKER))
            .ok()
            .is_some_and(|text| text.starts_with(SNAPSHOT_MARKER_PREFIX));
        marker_ok
            && dir.join("crates/gedk/Cargo.toml").is_file()
            && dir.join("crates/gedk-platform/Cargo.toml").is_file()
    }

    /// Same as [`Self::capture_if_matching`], additionally allowing the caller to specify a
    /// canonical `platform_origin_root` (the host's `gedk` checkout root) whose
    /// `crates/gedk-platform` path is written into the snapshot's `crates/gedk/Cargo.toml`.
    ///
    /// Keeping `gedk-platform` pointed at the host's canonical path guarantees `rustc`
    /// produces the exact same crate metadata hash (`Cs...`) as the host's loaded
    /// `libgedk_platform_dylib.so`, even when `live_root` is an isolated worktree.
    pub fn capture_if_matching_with_platform_origin(
        live_root: &Path,
        platform_origin_root: Option<&Path>,
        cache_dir: &Path,
        build_id: &str,
        expected_platform_source_hash: Option<&str>,
        actual_platform_source_hash_fn: impl FnOnce(&Path) -> Result<String, String>,
    ) -> Result<GedkSnapshot, String> {
        Self::capture_impl(
            live_root,
            platform_origin_root,
            cache_dir,
            build_id,
            expected_platform_source_hash,
            actual_platform_source_hash_fn,
        )
    }

    /// Returns a pinned snapshot for `build_id` under `cache_dir`, capturing one from `live_root`
    /// if a complete snapshot does not already exist.
    ///
    /// - If `cache_dir/<sanitized_build_id>` is already complete, it is returned immediately
    ///   without inspecting `live_root` or invoking `actual_platform_source_hash_fn` (so an
    ///   already-pinned build keeps working even if `live_root` is later edited or broken).
    /// - Otherwise, when `expected_platform_source_hash` is `Some(expected)`,
    ///   `actual_platform_source_hash_fn` is invoked with `live_root/crates/gedk-platform`
    ///   and must match `expected` before any files are copied.
    /// - Files are copied by value (`fs::copy`), never symlinked or hardlinked, staged into a
    ///   temporary directory, marked complete, and atomically renamed into place.
    pub fn capture_if_matching(
        live_root: &Path,
        cache_dir: &Path,
        build_id: &str,
        expected_platform_source_hash: Option<&str>,
        actual_platform_source_hash_fn: impl FnOnce(&Path) -> Result<String, String>,
    ) -> Result<GedkSnapshot, String> {
        Self::capture_impl(
            live_root,
            None,
            cache_dir,
            build_id,
            expected_platform_source_hash,
            actual_platform_source_hash_fn,
        )
    }

    fn capture_impl(
        live_root: &Path,
        platform_origin_root: Option<&Path>,
        cache_dir: &Path,
        build_id: &str,
        expected_platform_source_hash: Option<&str>,
        actual_platform_source_hash_fn: impl FnOnce(&Path) -> Result<String, String>,
    ) -> Result<GedkSnapshot, String> {
        let sanitized_id = sanitize_id(build_id);
        let target_dir = cache_dir.join(&sanitized_id);

        if Self::is_complete(&target_dir) {
            return Ok(GedkSnapshot {
                build_id: build_id.to_string(),
                snapshot_dir: target_dir,
            });
        }

        if let Some(expected) = expected_platform_source_hash {
            let platform_dir = live_root.join("crates/gedk-platform");
            let actual = actual_platform_source_hash_fn(&platform_dir)?;
            if actual != expected {
                return Err(
                    "live gedk-platform source no longer matches running host build; restart required before pinning"
                        .to_string(),
                );
            }
        }

        if !live_root.join("crates/gedk/Cargo.toml").is_file()
            || !live_root
                .join("crates/gedk-platform/Cargo.toml")
                .is_file()
        {
            return Err(format!(
                "live gedk checkout at {} is missing required crate manifests",
                live_root.display()
            ));
        }

        fs::create_dir_all(cache_dir).map_err(|err| {
            format!(
                "failed to create snapshot cache directory {}: {err}",
                cache_dir.display()
            )
        })?;

        let pid = std::process::id();
        let seq = SNAPSHOT_TMP_SEQ.fetch_add(1, Ordering::Relaxed);
        let tmp_dir = cache_dir.join(format!("{STAGING_DIR_PREFIX}{sanitized_id}-{pid}-{seq}"));
        let mut cleanup = StagingCleanup::new(tmp_dir.clone());

        fs::create_dir_all(&tmp_dir).map_err(|err| {
            format!(
                "failed to create snapshot staging directory {}: {err}",
                tmp_dir.display()
            )
        })?;

        copy_workspace_root_files(live_root, &tmp_dir)?;

        for &(_, rel_path) in GEDK_PATCH_CRATES {
            let src_crate = live_root.join(rel_path);
            if !src_crate.join("Cargo.toml").is_file() {
                continue;
            }
            let dst_crate = tmp_dir.join(rel_path);
            copy_crate_minimal(&src_crate, &dst_crate)?;
        }

        let origin_root = platform_origin_root
            .map(|p| {
                resolve_snapshot_origin(p)
                    .unwrap_or_else(|| fs::canonicalize(p).unwrap_or_else(|_| p.to_path_buf()))
            })
            .unwrap_or_else(|| {
                resolve_snapshot_origin(live_root).unwrap_or_else(|| {
                    fs::canonicalize(live_root).unwrap_or_else(|_| live_root.to_path_buf())
                })
            });
        rewrite_snapshot_platform_dep(
            &tmp_dir.join("crates/gedk/Cargo.toml"),
            &origin_root,
        )?;
        let origin_path = tmp_dir.join(SNAPSHOT_ORIGIN_FILE);
        let _ = fs::write(&origin_path, format!("{}\n", origin_root.display()));
        let live_canonical =
            fs::canonicalize(live_root).unwrap_or_else(|_| live_root.to_path_buf());
        let _ = fs::write(
            tmp_dir.join(SNAPSHOT_LIVE_SOURCE_FILE),
            format!("{}\n", live_canonical.display()),
        );

        let marker_path = tmp_dir.join(SNAPSHOT_COMPLETE_MARKER);
        fs::write(
            &marker_path,
            format!("{SNAPSHOT_MARKER_PREFIX}{build_id}\n"),
        )
        .map_err(|err| {
            format!(
                "failed to write snapshot completion marker {}: {err}",
                marker_path.display()
            )
        })?;

        if !Self::is_complete(&tmp_dir) {
            return Err(format!(
                "staged snapshot at {} failed completeness verification",
                tmp_dir.display()
            ));
        }

        match fs::rename(&tmp_dir, &target_dir) {
            Ok(()) => {
                cleanup.disarm();
            }
            Err(first_err) => {
                if Self::is_complete(&target_dir) {
                    // Another process finished pinning this build_id first; cleanup removes tmp_dir.
                    drop(cleanup);
                } else if target_dir.exists() {
                    // Replace a previously abandoned incomplete target directory.
                    let _ = fs::remove_dir_all(&target_dir);
                    match fs::rename(&tmp_dir, &target_dir) {
                        Ok(()) => cleanup.disarm(),
                        Err(retry_err) => {
                            if Self::is_complete(&target_dir) {
                                drop(cleanup);
                            } else {
                                return Err(format!(
                                    "failed to finalize snapshot {}: {retry_err} (initial error: {first_err})",
                                    target_dir.display()
                                ));
                            }
                        }
                    }
                } else {
                    return Err(format!(
                        "failed to rename snapshot {} to {}: {first_err}",
                        tmp_dir.display(),
                        target_dir.display()
                    ));
                }
            }
        }

        prune_old_snapshots(cache_dir, &target_dir, DEFAULT_MAX_COMPLETE_SNAPSHOTS);

        Ok(GedkSnapshot {
            build_id: build_id.to_string(),
            snapshot_dir: target_dir,
        })
    }

    /// Maintains a stable live overlay snapshot at `cache_dir/<sanitized_overlay_id>` for
    /// `Gedk`-scoped hot reloads, syncing only changed files under `crates/gedk/`
    /// in place so Cargo and `rustc` preserve 100% of their incremental compilation cache and
    /// crate metadata hashes across edits.
    pub fn sync_live_overlay_with_platform_origin(
        live_root: &Path,
        platform_origin_root: Option<&Path>,
        cache_dir: &Path,
        overlay_id: &str,
        changed_files: &[String],
        expected_platform_source_hash: Option<&str>,
        actual_platform_source_hash_fn: impl FnOnce(&Path) -> Result<String, String>,
    ) -> Result<GedkSnapshot, String> {
        if let Some(expected) = expected_platform_source_hash {
            let platform_dir = live_root.join("crates/gedk-platform");
            let actual = actual_platform_source_hash_fn(&platform_dir)?;
            if actual != expected {
                return Err(
                    "live gedk-platform source no longer matches running host build; restart required before pinning"
                        .to_string(),
                );
            }
        }

        let sanitized_id = sanitize_id(overlay_id);
        let target_dir = cache_dir.join(&sanitized_id);

        if !Self::is_complete(&target_dir) {
            return Self::capture_impl(
                live_root,
                platform_origin_root,
                cache_dir,
                overlay_id,
                None,
                |_| Ok(String::new()),
            );
        }

        let live_canonical =
            fs::canonicalize(live_root).unwrap_or_else(|_| live_root.to_path_buf());
        let prev_live = fs::read_to_string(target_dir.join(SNAPSHOT_LIVE_SOURCE_FILE))
            .ok()
            .map(|s| PathBuf::from(s.trim()));
        let same_live_root = prev_live.as_deref() == Some(live_canonical.as_path());

        let can_fast_sync = same_live_root
            && !changed_files.is_empty()
            && changed_files.iter().all(|rel| {
                let norm = rel.trim().replace('\\', "/");
                norm != "crates/gedk/Cargo.toml"
                    && !norm.ends_with('/')
                    && !live_root.join(&norm).is_dir()
            });

        if can_fast_sync {
            for rel in changed_files {
                let norm = rel.trim().replace('\\', "/");
                let norm = norm.trim_start_matches("./");
                if !norm.starts_with("crates/gedk/") {
                    continue;
                }
                let src = live_root.join(norm);
                let dst = target_dir.join(norm);
                if src.is_file() {
                    sync_file_if_changed(&src, &dst)?;
                } else if !src.exists() && dst.is_file() {
                    let _ = fs::remove_file(&dst);
                }
            }
        } else {
            let src_kit = live_root.join("crates/gedk");
            let dst_kit = target_dir.join("crates/gedk");
            for dir_name in ["src", "assets", "resources"] {
                let src_sub = src_kit.join(dir_name);
                let dst_sub = dst_kit.join(dir_name);
                if src_sub.is_dir() {
                    sync_dir_incremental(&src_sub, &dst_sub, 0)?;
                } else if dst_sub.is_dir() {
                    let _ = fs::remove_dir_all(&dst_sub);
                }
            }
            let _ = fs::write(
                target_dir.join(SNAPSHOT_LIVE_SOURCE_FILE),
                format!("{}\n", live_canonical.display()),
            );
        }

        Ok(GedkSnapshot {
            build_id: overlay_id.to_string(),
            snapshot_dir: target_dir,
        })
    }

    /// Returns an [`GedkPatchOverride`] pointing at this pinned snapshot.
    pub fn patch_override(&self) -> GedkPatchOverride {
        GedkPatchOverride {
            root_dir: self.snapshot_dir.clone(),
        }
    }
}

/// If `dir` is a pinned `gedk` snapshot directory containing `.gedk-origin`,
/// returns the live checkout path recorded there (when it still exists on disk).
pub fn resolve_snapshot_origin(dir: &Path) -> Option<PathBuf> {
    let raw = fs::read_to_string(dir.join(SNAPSHOT_ORIGIN_FILE)).ok()?;
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    let path = PathBuf::from(trimmed);
    path.exists().then_some(path)
}

/// Rewrites `path = "../gedk-platform"` in a snapshot's `crates/gedk/Cargo.toml`
/// to the host's canonical `<origin_root>/crates/gedk-platform` path so `rustc` preserves
/// the host `libgedk_platform_dylib`'s exact symbol mangling hash (`Cs...`).
fn rewrite_snapshot_platform_dep(
    gedk_manifest: &Path,
    origin_root: &Path,
) -> Result<(), String> {
    let platform_dir = origin_root.join("crates/gedk-platform");
    if !platform_dir.join("Cargo.toml").is_file() || !gedk_manifest.is_file() {
        return Ok(());
    }
    let content = fs::read_to_string(gedk_manifest).map_err(|err| {
        format!(
            "failed to read snapshot manifest {}: {err}",
            gedk_manifest.display()
        )
    })?;
    let escaped = escape_toml_basic_string(&platform_dir.to_string_lossy());
    let replaced = content
        .replace(
            "path = \"../gedk-platform\"",
            &format!("path = \"{escaped}\""),
        )
        .replace(
            "path = '../gedk-platform'",
            &format!("path = \"{escaped}\""),
        );
    if replaced != content {
        fs::write(gedk_manifest, replaced).map_err(|err| {
            format!(
                "failed to rewrite platform path in {}: {err}",
                gedk_manifest.display()
            )
        })?;
    }
    Ok(())
}

/// Retains `keep_dir` plus the newest complete snapshots under `cache_dir` up to `max_complete`
/// total snapshots, and deletes stale `.tmp-*` staging directories older than 1 hour.
pub fn prune_old_snapshots(cache_dir: &Path, keep_dir: &Path, max_complete: usize) {
    prune_old_snapshots_with_now(cache_dir, keep_dir, max_complete, SystemTime::now());
}

fn prune_old_snapshots_with_now(
    cache_dir: &Path,
    keep_dir: &Path,
    max_complete: usize,
    now: SystemTime,
) {
    let Ok(entries) = fs::read_dir(cache_dir) else {
        return;
    };

    let canon_keep = fs::canonicalize(keep_dir).ok();
    let mut keep_is_complete_in_cache = false;
    let mut other_complete: Vec<(SystemTime, PathBuf)> = Vec::new();

    for entry in entries.flatten() {
        let path = entry.path();
        let is_keep = path == keep_dir
            || canon_keep
                .as_ref()
                .is_some_and(|ck| fs::canonicalize(&path).ok().as_ref() == Some(ck));

        if is_keep {
            if GedkSnapshot::is_complete(&path) {
                keep_is_complete_in_cache = true;
            }
            continue;
        }

        let name = entry.file_name();
        let name_str = name.to_string_lossy();

        if name_str.starts_with(STAGING_DIR_PREFIX) {
            if let Ok(meta) = entry.metadata()
                && let Ok(modified) = meta.modified()
                && now
                    .duration_since(modified)
                    .is_ok_and(|age| age >= STALE_STAGING_MAX_AGE)
            {
                let _ = if meta.is_dir() {
                    fs::remove_dir_all(&path)
                } else {
                    fs::remove_file(&path)
                };
            }
            continue;
        }

        if path.is_dir() && GedkSnapshot::is_complete(&path) {
            let mtime = snapshot_mtime(&path);
            other_complete.push((mtime, path));
        }
    }

    // Sort newest first; break ties deterministically by path.
    other_complete.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| b.1.cmp(&a.1)));

    let keep_others = if keep_is_complete_in_cache {
        max_complete.saturating_sub(1)
    } else {
        max_complete
    };

    for (_, old_path) in other_complete.into_iter().skip(keep_others) {
        let _ = fs::remove_dir_all(&old_path);
    }
}

fn snapshot_mtime(dir: &Path) -> SystemTime {
    dir.join(SNAPSHOT_COMPLETE_MARKER)
        .metadata()
        .and_then(|m| m.modified())
        .or_else(|_| dir.metadata().and_then(|m| m.modified()))
        .unwrap_or(SystemTime::UNIX_EPOCH)
}

/// Checks whether `manifest_path` (or its enclosing workspace `Cargo.toml`) declares a
/// `[patch.crates-io]` entry referencing an `gedk` crate.
///
/// Cargo's `--config patch.crates-io.<crate>.path="..."` override only redirects dependencies that
/// are resolved through `crates-io` (typically patched in `[patch.crates-io]`), not direct
/// `path = "..."` dependencies. Callers use this check to decide whether CLI patch overrides will
/// take effect for a given application manifest.
pub fn detect_patch_crates_io_support(manifest_path: &Path) -> bool {
    let manifest_file = if manifest_path.is_dir() {
        manifest_path.join("Cargo.toml")
    } else {
        manifest_path.to_path_buf()
    };

    if let Ok(contents) = fs::read_to_string(&manifest_file) {
        if toml_has_gedk_crates_io_patch(&contents) {
            return true;
        }
        // If this manifest is already a workspace root, Cargo does not inherit patches from above.
        if toml_has_workspace_table(&contents) {
            return false;
        }
    }

    let Some(mut dir) = manifest_file.parent().and_then(Path::parent) else {
        return false;
    };

    loop {
        let candidate = dir.join("Cargo.toml");
        if candidate.is_file()
            && let Ok(contents) = fs::read_to_string(&candidate)
            && toml_has_workspace_table(&contents)
        {
            return toml_has_gedk_crates_io_patch(&contents);
        }
        match dir.parent() {
            Some(parent) => dir = parent,
            None => return false,
        }
    }
}

fn toml_has_workspace_table(contents: &str) -> bool {
    for raw_line in contents.lines() {
        let line = strip_toml_comment(raw_line).trim();
        let Some(header) = parse_toml_table_header(line) else {
            continue;
        };
        let segments = split_toml_key_path(header);
        if segments.first().is_some_and(|s| s == "workspace") {
            return true;
        }
    }
    false
}

fn toml_has_gedk_crates_io_patch(contents: &str) -> bool {
    let mut in_patch_crates_io = false;
    for raw_line in contents.lines() {
        let line = strip_toml_comment(raw_line).trim();
        if line.is_empty() {
            continue;
        }
        if let Some(header) = parse_toml_table_header(line) {
            let segments = split_toml_key_path(header);
            if segments.len() >= 2 && segments[0] == "patch" && segments[1] == "crates-io" {
                if segments.len() == 2 {
                    in_patch_crates_io = true;
                } else {
                    // Sub-table syntax: `[patch.crates-io.gedk]`
                    if is_gedk_patch_crate(&segments[2]) {
                        return true;
                    }
                    in_patch_crates_io = false;
                }
            } else {
                in_patch_crates_io = false;
            }
            continue;
        }

        if in_patch_crates_io && let Some((lhs, _)) = line.split_once('=') {
            let segments = split_toml_key_path(lhs.trim());
            if let Some(first) = segments.first()
                && is_gedk_patch_crate(first)
            {
                return true;
            }
        }
    }
    false
}

fn is_gedk_patch_crate(name: &str) -> bool {
    GEDK_PATCH_CRATES
        .iter()
        .any(|&(crate_name, _)| crate_name == name)
}

fn strip_toml_comment(line: &str) -> &str {
    let mut in_double = false;
    let mut in_single = false;
    let mut escaped = false;
    for (idx, ch) in line.char_indices() {
        if escaped {
            escaped = false;
            continue;
        }
        if in_double {
            match ch {
                '\\' => escaped = true,
                '"' => in_double = false,
                _ => {}
            }
        } else if in_single {
            if ch == '\'' {
                in_single = false;
            }
        } else {
            match ch {
                '"' => in_double = true,
                '\'' => in_single = true,
                '#' => return &line[..idx],
                _ => {}
            }
        }
    }
    line
}

fn parse_toml_table_header(trimmed: &str) -> Option<&str> {
    // Ignore array-of-tables headers `[[...]]`.
    if trimmed.starts_with("[[") {
        return None;
    }
    trimmed
        .strip_prefix('[')
        .and_then(|s| s.strip_suffix(']'))
        .map(str::trim)
}

fn split_toml_key_path(input: &str) -> Vec<String> {
    let mut segments = Vec::new();
    let mut current = String::new();
    let mut in_double = false;
    let mut in_single = false;
    let mut escaped = false;

    for ch in input.chars() {
        if escaped {
            current.push(ch);
            escaped = false;
            continue;
        }
        if in_double {
            match ch {
                '\\' => escaped = true,
                '"' => in_double = false,
                other => current.push(other),
            }
        } else if in_single {
            if ch == '\'' {
                in_single = false;
            } else {
                current.push(ch);
            }
        } else {
            match ch {
                '"' => in_double = true,
                '\'' => in_single = true,
                '.' => {
                    let seg = current.trim().to_string();
                    if !seg.is_empty() {
                        segments.push(seg);
                    }
                    current.clear();
                }
                other => current.push(other),
            }
        }
    }

    let seg = current.trim().to_string();
    if !seg.is_empty() {
        segments.push(seg);
    }
    segments
}

/// Escapes `value` for inclusion inside a TOML basic string (`"..."`).
fn escape_toml_basic_string(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    for ch in value.chars() {
        match ch {
            '\\' => out.push_str("\\\\"),
            '"' => out.push_str("\\\""),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 || c as u32 == 0x7F => {
                out.push_str(&format!("\\u{:04x}", c as u32));
            }
            other => out.push(other),
        }
    }
    out
}

/// Sanitizes an arbitrary identifier (such as a `build_id` or `app_name`) into a single safe path
/// component that cannot escape its parent directory or collide with `.tmp-*` staging directories.
fn sanitize_id(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    for ch in raw.trim().chars() {
        if ch.is_ascii_alphanumeric() || matches!(ch, '-' | '_' | '.') {
            out.push(ch);
        } else {
            out.push('_');
        }
    }
    // Prevent path traversal (`..`) and leading dots (`.tmp-*`, hidden files).
    while out.contains("..") {
        out = out.replace("..", "_");
    }
    if out.starts_with('.') {
        out = format!("_{}", out.trim_start_matches('.'));
    }
    if out.is_empty() || out.chars().all(|c| c == '_' || c == '.') {
        "default".to_string()
    } else {
        out
    }
}

fn copy_workspace_root_files(live_root: &Path, dst_root: &Path) -> Result<(), String> {
    for file_name in ["Cargo.toml", "Cargo.lock", "README.md"] {
        let src = live_root.join(file_name);
        if src.is_file() {
            copy_regular_file(&src, &dst_root.join(file_name))?;
        }
    }
    Ok(())
}

fn copy_crate_minimal(src_crate: &Path, dst_crate: &Path) -> Result<(), String> {
    fs::create_dir_all(dst_crate).map_err(|err| {
        format!(
            "failed to create snapshot crate directory {}: {err}",
            dst_crate.display()
        )
    })?;

    for file_name in ["Cargo.toml", "build.rs", "README.md", "LICENSE"] {
        let src = src_crate.join(file_name);
        if src.is_file() {
            copy_regular_file(&src, &dst_crate.join(file_name))?;
        }
    }

    for dir_name in ["src", "assets", "resources"] {
        let src = src_crate.join(dir_name);
        if src.is_dir() {
            copy_dir_recursive(&src, &dst_crate.join(dir_name), 0)?;
        }
    }

    Ok(())
}

fn copy_dir_recursive(src: &Path, dst: &Path, depth: usize) -> Result<(), String> {
    if depth > MAX_COPY_DEPTH {
        return Err(format!(
            "snapshot copy exceeded maximum directory depth at {}",
            src.display()
        ));
    }
    fs::create_dir_all(dst)
        .map_err(|err| format!("failed to create directory {}: {err}", dst.display()))?;

    let entries = fs::read_dir(src)
        .map_err(|err| format!("failed to read directory {}: {err}", src.display()))?;

    for entry in entries {
        let entry = entry
            .map_err(|err| format!("failed to read directory entry in {}: {err}", src.display()))?;
        let name = entry.file_name();
        let name_str = name.to_string_lossy();
        let src_path = entry.path();
        let dst_path = dst.join(&name);

        let meta = fs::metadata(&src_path)
            .map_err(|err| format!("failed to stat source path {}: {err}", src_path.display()))?;

        if meta.is_dir() {
            if SKIPPED_DIR_NAMES.contains(&name_str.as_ref()) {
                continue;
            }
            copy_dir_recursive(&src_path, &dst_path, depth + 1)?;
        } else if meta.is_file() {
            copy_regular_file(&src_path, &dst_path)?;
        }
    }

    Ok(())
}

/// Copies file contents by value into a fresh regular file (never creating symlinks or hardlinks).
fn copy_regular_file(src: &Path, dst: &Path) -> Result<(), String> {
    fs::copy(src, dst).map_err(|err| {
        format!(
            "failed to copy {} to {}: {err}",
            src.display(),
            dst.display()
        )
    })?;
    Ok(())
}

/// Copies `src` to `dst` only when `dst` is missing or its contents differ from `src`, preserving
/// `dst`'s modification time for unchanged files so `rustc` incremental compilation stays warm.
fn sync_file_if_changed(src: &Path, dst: &Path) -> Result<(), String> {
    let src_bytes =
        fs::read(src).map_err(|err| format!("failed to read {}: {err}", src.display()))?;
    if let Ok(dst_bytes) = fs::read(dst)
        && dst_bytes == src_bytes
    {
        return Ok(());
    }
    if let Some(parent) = dst.parent() {
        fs::create_dir_all(parent)
            .map_err(|err| format!("failed to create directory {}: {err}", parent.display()))?;
    }
    fs::write(dst, &src_bytes).map_err(|err| {
        format!(
            "failed to sync {} to {}: {err}",
            src.display(),
            dst.display()
        )
    })?;
    Ok(())
}

/// Incrementally synchronizes `src` into `dst`, writing only files whose contents changed and
/// removing files or subdirectories that no longer exist in `src`.
fn sync_dir_incremental(src: &Path, dst: &Path, depth: usize) -> Result<(), String> {
    if depth > MAX_COPY_DEPTH {
        return Err(format!(
            "snapshot sync exceeded maximum directory depth at {}",
            src.display()
        ));
    }
    fs::create_dir_all(dst)
        .map_err(|err| format!("failed to create directory {}: {err}", dst.display()))?;

    let mut seen_names = std::collections::HashSet::new();
    let entries = fs::read_dir(src)
        .map_err(|err| format!("failed to read directory {}: {err}", src.display()))?;
    for entry in entries {
        let entry = entry
            .map_err(|err| format!("failed to read directory entry in {}: {err}", src.display()))?;
        let name = entry.file_name();
        let name_str = name.to_string_lossy();
        let src_path = entry.path();
        let dst_path = dst.join(&name);

        let meta = fs::metadata(&src_path)
            .map_err(|err| format!("failed to stat source path {}: {err}", src_path.display()))?;

        if meta.is_dir() {
            if SKIPPED_DIR_NAMES.contains(&name_str.as_ref()) {
                continue;
            }
            seen_names.insert(name);
            sync_dir_incremental(&src_path, &dst_path, depth + 1)?;
        } else if meta.is_file() {
            seen_names.insert(name);
            sync_file_if_changed(&src_path, &dst_path)?;
        }
    }

    if let Ok(dst_entries) = fs::read_dir(dst) {
        for entry in dst_entries.flatten() {
            let name = entry.file_name();
            if !seen_names.contains(&name) {
                let path = entry.path();
                if path.is_dir() {
                    let _ = fs::remove_dir_all(&path);
                } else {
                    let _ = fs::remove_file(&path);
                }
            }
        }
    }

    Ok(())
}

struct StagingCleanup {
    dir: PathBuf,
    armed: bool,
}

impl StagingCleanup {
    fn new(dir: PathBuf) -> Self {
        Self { dir, armed: true }
    }

    fn disarm(&mut self) {
        self.armed = false;
    }
}

impl Drop for StagingCleanup {
    fn drop(&mut self) {
        if self.armed && self.dir.exists() {
            let _ = fs::remove_dir_all(&self.dir);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicUsize;

    static TEST_DIR_SEQ: AtomicUsize = AtomicUsize::new(1);

    struct TempTestDir(PathBuf);

    impl TempTestDir {
        fn new(label: &str) -> Self {
            let seq = TEST_DIR_SEQ.fetch_add(1, Ordering::Relaxed);
            let dir = std::env::temp_dir().join(format!(
                "gedk-snapshot-test-{label}-{}-{seq}",
                std::process::id()
            ));
            let _ = fs::remove_dir_all(&dir);
            fs::create_dir_all(&dir).expect("create temp test dir");
            Self(dir)
        }

        fn path(&self) -> &Path {
            &self.0
        }
    }

    impl Drop for TempTestDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn create_fake_live_checkout(root: &Path) {
        fs::create_dir_all(root.join("crates/gedk/src")).unwrap();
        fs::create_dir_all(root.join("crates/gedk/assets")).unwrap();
        fs::create_dir_all(root.join("crates/gedk/tests")).unwrap();
        fs::create_dir_all(root.join("crates/gedk/examples")).unwrap();
        fs::create_dir_all(root.join("crates/gedk/target")).unwrap();
        fs::create_dir_all(root.join("crates/gedk-platform/src")).unwrap();

        fs::write(
            root.join("Cargo.toml"),
            "[workspace]\nmembers = [\"crates/gedk\", \"crates/gedk-platform\"]\n",
        )
        .unwrap();
        fs::write(root.join("Cargo.lock"), "# lockfile\n").unwrap();
        fs::write(
            root.join("crates/gedk/Cargo.toml"),
            "[package]\nname = \"gedk\"\nversion = \"0.1.0\"\n",
        )
        .unwrap();
        fs::write(root.join("crates/gedk/build.rs"), "fn main() {}\n").unwrap();
        fs::write(
            root.join("crates/gedk/src/lib.rs"),
            "pub fn version() -> u32 { 42 }\n",
        )
        .unwrap();
        fs::write(root.join("crates/gedk/assets/font.bin"), b"fontdata").unwrap();
        fs::write(
            root.join("crates/gedk/tests/skip_me.rs"),
            "#[test] fn ignored() {}\n",
        )
        .unwrap();
        fs::write(
            root.join("crates/gedk/examples/skip_me.rs"),
            "fn main() {}\n",
        )
        .unwrap();
        fs::write(
            root.join("crates/gedk/target/artifact.rlib"),
            b"junk",
        )
        .unwrap();
        fs::write(
            root.join("crates/gedk-platform/Cargo.toml"),
            "[package]\nname = \"gedk-platform\"\nversion = \"0.1.0\"\n",
        )
        .unwrap();
        fs::write(
            root.join("crates/gedk-platform/src/lib.rs"),
            "pub fn platform_abi() -> u32 { 1 }\n",
        )
        .unwrap();
    }

    #[test]
    fn capture_if_matching_copies_by_value_and_survives_live_root_corruption() {
        let tmp = TempTestDir::new("capture-survives");
        let live = tmp.path().join("live");
        let cache = tmp.path().join("cache");
        create_fake_live_checkout(&live);

        let snap = GedkSnapshot::capture_if_matching(
            &live,
            &cache,
            "build-001",
            Some("hash-abc"),
            |platform_dir| {
                assert_eq!(platform_dir, live.join("crates/gedk-platform"));
                Ok("hash-abc".to_string())
            },
        )
        .expect("capture succeeds");

        assert_eq!(snap.build_id, "build-001");
        assert!(GedkSnapshot::is_complete(&snap.snapshot_dir));

        let snap_lib = snap.snapshot_dir.join("crates/gedk/src/lib.rs");
        let meta = fs::symlink_metadata(&snap_lib).expect("snapshot file metadata");
        assert!(meta.file_type().is_file());
        assert!(!meta.file_type().is_symlink());

        // Minimal copy includes build.rs + assets/, skips tests/, examples/, target/.
        assert!(snap.snapshot_dir.join("Cargo.lock").is_file());
        assert!(
            snap.snapshot_dir
                .join("crates/gedk/build.rs")
                .is_file()
        );
        assert!(
            snap.snapshot_dir
                .join("crates/gedk/assets/font.bin")
                .is_file()
        );
        assert!(!snap.snapshot_dir.join("crates/gedk/tests").exists());
        assert!(
            !snap
                .snapshot_dir
                .join("crates/gedk/examples")
                .exists()
        );
        assert!(!snap.snapshot_dir.join("crates/gedk/target").exists());

        // Corrupt and delete the live checkout; snapshot content must be untouched and reused
        // without even invoking the platform hash callback.
        fs::write(
            live.join("crates/gedk/src/lib.rs"),
            "SYNTAX ERROR {{{",
        )
        .expect("corrupt live file");
        fs::remove_dir_all(&live).expect("delete live root");

        assert_eq!(
            fs::read_to_string(&snap_lib).expect("read snap lib"),
            "pub fn version() -> u32 { 42 }\n"
        );

        let reused = GedkSnapshot::capture_if_matching(
            &live,
            &cache,
            "build-001",
            Some("hash-abc"),
            |_| panic!("hash function must not be called when complete snapshot exists"),
        )
        .expect("reuses existing complete snapshot");
        assert_eq!(reused, snap);
    }

    #[test]
    fn capture_if_matching_rejects_mismatched_platform_hash() {
        let tmp = TempTestDir::new("hash-mismatch");
        let live = tmp.path().join("live");
        let cache = tmp.path().join("cache");
        create_fake_live_checkout(&live);

        let err = GedkSnapshot::capture_if_matching(
            &live,
            &cache,
            "build-mismatch",
            Some("expected-hash"),
            |_| Ok("different-hash".to_string()),
        )
        .expect_err("must reject mismatched platform hash");

        assert!(
            err.contains("live gedk-platform source no longer matches"),
            "unexpected error: {err}"
        );
        assert!(!cache.join("build-mismatch").exists());
    }

    #[test]
    fn prune_old_snapshots_keeps_current_and_newest_and_removes_stale_tmp() {
        let tmp = TempTestDir::new("prune");
        let cache = tmp.path().join("cache");
        fs::create_dir_all(&cache).unwrap();

        let make_complete = |name: &str| {
            let dir = cache.join(name);
            fs::create_dir_all(dir.join("crates/gedk")).unwrap();
            fs::create_dir_all(dir.join("crates/gedk-platform")).unwrap();
            fs::write(dir.join("crates/gedk/Cargo.toml"), "").unwrap();
            fs::write(dir.join("crates/gedk-platform/Cargo.toml"), "").unwrap();
            fs::write(
                dir.join(SNAPSHOT_COMPLETE_MARKER),
                format!("{SNAPSHOT_MARKER_PREFIX}{name}\n"),
            )
            .unwrap();
            dir
        };

        let s1 = make_complete("snap-1");
        std::thread::sleep(Duration::from_millis(20));
        let s2 = make_complete("snap-2");
        std::thread::sleep(Duration::from_millis(20));
        let s3 = make_complete("snap-3");
        std::thread::sleep(Duration::from_millis(20));
        let s4 = make_complete("snap-4");

        let stale_tmp = cache.join(".tmp-abandoned-123-1");
        fs::create_dir_all(&stale_tmp).unwrap();
        let fresh_tmp = cache.join(".tmp-active-999-2");
        fs::create_dir_all(&fresh_tmp).unwrap();

        // Keep `s1` explicitly even though it is oldest, plus 2 newest others (`s4`, `s3`) = 3 total.
        // Use a simulated clock 2 hours in the future only for stale check, OR test fresh first:
        prune_old_snapshots_with_now(&cache, &s1, 3, SystemTime::now());
        assert!(s1.exists(), "keep_dir must always survive");
        assert!(s4.exists(), "newest other snapshot survives");
        assert!(s3.exists(), "second newest other snapshot survives");
        assert!(!s2.exists(), "oldest excess snapshot should be pruned");
        assert!(fresh_tmp.exists(), "recent .tmp dir must not be deleted");

        // Advancing `now` past 1 hour cleans up abandoned `.tmp-*` directories.
        let two_hours_later = SystemTime::now() + Duration::from_secs(7200);
        prune_old_snapshots_with_now(&cache, &s1, 3, two_hours_later);
        assert!(!stale_tmp.exists(), "stale .tmp dir should be pruned");
        assert!(!fresh_tmp.exists(), "aged .tmp dir should be pruned");
        assert!(s1.exists());
    }

    #[test]
    fn patch_override_emits_only_present_crates_and_escapes_toml_chars() {
        let tmp = TempTestDir::new("patch-args");
        #[cfg(unix)]
        let root = tmp.path().join(r#"dir "with" quotes\and\slashes"#);
        #[cfg(not(unix))]
        let root = tmp.path().join("dir with spaces");
        fs::create_dir_all(root.join("crates/gedk")).unwrap();
        fs::create_dir_all(root.join("crates/gedk-platform")).unwrap();
        fs::write(root.join("crates/gedk/Cargo.toml"), "").unwrap();
        fs::write(root.join("crates/gedk-platform/Cargo.toml"), "").unwrap();
        // Intentionally omit gedk-platform-dylib.

        let override_cfg = GedkPatchOverride::new(&root);
        let args = override_cfg.cargo_config_args();

        assert_eq!(args.len(), 4);
        assert_eq!(args[0], "--config");
        assert!(args[1].starts_with("patch.crates-io.gedk.path=\""));
        assert!(args[1].ends_with('"'));
        #[cfg(unix)]
        {
            assert!(args[1].contains(r#"\"with\""#));
            assert!(args[1].contains(r#"\\and\\slashes"#));
        }

        assert_eq!(args[2], "--config");
        assert!(args[3].starts_with("patch.crates-io.gedk-platform.path=\""));
        assert!(
            !args
                .iter()
                .any(|a| a.contains("gedk-platform-dylib"))
        );

        // Verify explicit escaping helper on Windows-style path with quotes and control chars.
        assert_eq!(
            escape_toml_basic_string(r#"C:\Users\dev\"kit"\crates\gedk"#),
            r#"C:\\Users\\dev\\\"kit\"\\crates\\gedk"#
        );
    }

    #[test]
    fn detect_patch_crates_io_support_distinguishes_patch_from_direct_path() {
        let tmp = TempTestDir::new("detect-patch");

        // 1. Direct path dependency only -> false
        let direct_dir = tmp.path().join("direct");
        fs::create_dir_all(&direct_dir).unwrap();
        let direct_manifest = direct_dir.join("Cargo.toml");
        fs::write(
            &direct_manifest,
            r#"
[package]
name = "my-app"
version = "0.1.0"

[dependencies]
gedk = { path = "../godot-platform-rs/crates/gedk" }
# [patch.crates-io]
# gedk = { path = "../ignored" }
"#,
        )
        .unwrap();
        assert!(!detect_patch_crates_io_support(&direct_manifest));

        // 2. [patch.crates-io] with gedk -> true
        let patched_dir = tmp.path().join("patched");
        fs::create_dir_all(&patched_dir).unwrap();
        let patched_manifest = patched_dir.join("Cargo.toml");
        fs::write(
            &patched_manifest,
            r#"
[package]
name = "my-app"
version = "0.1.0"

[dependencies]
gedk = "0.1.0"

[patch.crates-io]
gedk = { path = "../godot-platform-rs/crates/gedk" }
"#,
        )
        .unwrap();
        assert!(detect_patch_crates_io_support(&patched_manifest));

        // 3. Workspace member inherits [patch.crates-io] from workspace Cargo.toml -> true
        let ws_root = tmp.path().join("ws");
        let member = ws_root.join("crates/ui");
        fs::create_dir_all(&member).unwrap();
        fs::write(
            ws_root.join("Cargo.toml"),
            r#"
[workspace]
members = ["crates/ui"]

[patch."crates-io".gedk-platform]
path = "../godot-platform-rs/crates/gedk-platform"
"#,
        )
        .unwrap();
        let member_manifest = member.join("Cargo.toml");
        fs::write(
            &member_manifest,
            "[package]\nname = \"ui\"\nversion = \"0.1.0\"\n",
        )
        .unwrap();
        assert!(detect_patch_crates_io_support(&member_manifest));

        // 4. [patch.crates-io] patching an unrelated crate -> false
        let unrelated_dir = tmp.path().join("unrelated");
        fs::create_dir_all(&unrelated_dir).unwrap();
        let unrelated_manifest = unrelated_dir.join("Cargo.toml");
        fs::write(
            &unrelated_manifest,
            r#"
[package]
name = "other"
version = "0.1.0"

[patch.crates-io]
serde = { path = "../serde" }
"#,
        )
        .unwrap();
        assert!(!detect_patch_crates_io_support(&unrelated_manifest));
    }

    #[test]
    fn default_cache_dirs_respect_xdg_home_and_temp_fallback() {
        let tmp = Path::new("/tmp/fallback");
        assert_eq!(
            resolve_snapshot_cache_dir(
                Some(OsStr::new("/xdg/cache")),
                Some(OsStr::new("/home/u")),
                tmp
            ),
            PathBuf::from("/xdg/cache/gedk/snapshots")
        );
        assert_eq!(
            resolve_snapshot_cache_dir(None, Some(OsStr::new("/home/u")), tmp),
            PathBuf::from("/home/u/.cache/gedk/snapshots")
        );
        assert_eq!(
            resolve_snapshot_cache_dir(Some(OsStr::new("")), None, tmp),
            PathBuf::from("/tmp/fallback/gedk-snapshots")
        );
        assert_eq!(
            resolve_hot_target_dir("My App / v2", Some(OsStr::new("/xdg/cache")), None, tmp),
            PathBuf::from("/xdg/cache/gedk/hot-target/My_App___v2")
        );
        assert_eq!(sanitize_id("../evil..name"), "__evil_name");
        assert_eq!(sanitize_id(".hidden"), "_hidden");
        assert_eq!(sanitize_id("   "), "default");
    }

    #[test]
    fn snapshot_records_and_resolves_live_origin_checkout() {
        let tmp = TempTestDir::new("origin");
        let live = tmp.path().join("live-kit");
        let cache = tmp.path().join("cache");
        create_fake_live_checkout(&live);

        let snap =
            GedkSnapshot::capture_if_matching(&live, &cache, "build-origin-1", None, |_| {
                Ok("unused".to_string())
            })
            .expect("capture snapshot");

        let expected = fs::canonicalize(&live).unwrap();
        assert_eq!(
            resolve_snapshot_origin(&snap.snapshot_dir),
            Some(expected.clone())
        );

        // A second snapshot captured from the first preserves the original live origin.
        let snap2 = GedkSnapshot::capture_if_matching(
            &snap.snapshot_dir,
            &cache,
            "build-origin-2",
            None,
            |_| Ok("unused".to_string()),
        )
        .expect("capture chained snapshot");
        assert_eq!(resolve_snapshot_origin(&snap2.snapshot_dir), Some(expected));
    }

    #[test]
    fn sync_live_overlay_reuses_stable_dir_and_preserves_unchanged_file_mtimes() {
        let tmp = TempTestDir::new("live-overlay");
        let live = tmp.path().join("live-kit");
        let cache = tmp.path().join("cache");
        create_fake_live_checkout(&live);
        fs::write(
            live.join("crates/gedk/src/extra.rs"),
            "pub fn a() -> u32 { 1 }\n",
        )
        .unwrap();

        let snap1 = GedkSnapshot::sync_live_overlay_with_platform_origin(
            &live,
            Some(&live),
            &cache,
            "build-1-ok-live",
            &["crates/gedk/src/lib.rs".to_string()],
            None,
            |_| Ok("unused".to_string()),
        )
        .expect("initial overlay capture");

        let extra_dst = snap1.snapshot_dir.join("crates/gedk/src/extra.rs");
        let lib_dst = snap1.snapshot_dir.join("crates/gedk/src/lib.rs");
        let extra_mtime_before = fs::metadata(&extra_dst).unwrap().modified().unwrap();

        std::thread::sleep(Duration::from_millis(20));
        fs::write(
            live.join("crates/gedk/src/lib.rs"),
            "pub fn live() -> &'static str { \"v2\" }\n",
        )
        .unwrap();

        let snap2 = GedkSnapshot::sync_live_overlay_with_platform_origin(
            &live,
            Some(&live),
            &cache,
            "build-1-ok-live",
            &["crates/gedk/src/lib.rs".to_string()],
            None,
            |_| Ok("unused".to_string()),
        )
        .expect("incremental overlay sync");

        assert_eq!(snap1.snapshot_dir, snap2.snapshot_dir);
        assert!(fs::read_to_string(&lib_dst).unwrap().contains("\"v2\""));
        let extra_mtime_after = fs::metadata(&extra_dst).unwrap().modified().unwrap();
        assert_eq!(
            extra_mtime_before, extra_mtime_after,
            "unchanged files in live overlay must keep their mtime so rustc incremental stays warm"
        );

        // Removing a file in live_root removes it from the overlay on sync.
        fs::remove_file(live.join("crates/gedk/src/extra.rs")).unwrap();
        let _snap3 = GedkSnapshot::sync_live_overlay_with_platform_origin(
            &live,
            Some(&live),
            &cache,
            "build-1-ok-live",
            &["crates/gedk/src/extra.rs".to_string()],
            None,
            |_| Ok("unused".to_string()),
        )
        .expect("sync deletion");
        assert!(
            !extra_dst.exists(),
            "deleted file should be removed from overlay"
        );
    }
}
