//! Warm `rustc` build-plan replay for sub-300ms in-app hot reloads.
//!
//! Invoking `cargo build` on every hot-reload edit pays Cargo startup, manifest/lockfile parsing,
//! dependency-graph fingerprinting, `rustc-wrapper` (`sccache`) IPC, and (for release hosts)
//! non-incremental `-O3` codegen—easily 600ms to 15s even for a one-line UI edit.
//!
//! This module captures the exact per-crate `rustc` invocations from a Cargo build (`-vv` +
//! `--message-format=json`), persists them per build signature inside the hot target directory,
//! and replays ONLY the dirty workspace crates directly via `rustc` on subsequent hot reloads:
//!
//! - Zero Cargo invocation overhead and zero `RUSTC_WRAPPER` (`sccache`) overhead.
//! - Overrides only the hot workspace crates to `-C opt-level=0 -C debuginfo=0
//!   -C codegen-units=256 -C incremental=<hot-incr>` while keeping `-C metadata`, `--cfg`,
//!   `-C debug-assertions`, and all `--extern` paths identical so ABI and symbol mangling hashes
//!   (`Cs...`) match even a `--release` host's `libgedk_platform_dylib.so`.
//! - Links the final `cdylib` straight to a unique staged `.tmp` path in `stage_dir` and
//!   atomically renames it into place—zero multi-megabyte file copies.
//! - Parses direct `rustc --error-format=json` diagnostics with identical scope attribution, and
//!   transparently falls back to Cargo if any manifest, lockfile, extern artifact, or linker step
//!   is stale or unrecognized.

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::fs;
use std::path::{Component, Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant, UNIX_EPOCH};

use gedk_platform::hot_reload::{
    PLATFORM_BUILD_ID, PLATFORM_RUSTC_VERSION, allocate_staged_library_paths,
};

use super::diagnostics::{ParsedBuildDiagnostics, parse_rustc_json_diagnostics};
use super::json::{JsonVal, parse_json};

const PLAN_FORMAT_VERSION: u64 = 1;
const FNV1A_OFFSET_BASIS: u64 = 0xcbf29ce484222325;
const FNV1A_PRIME: u64 = 0x100000001b3;

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct FileStampEntry {
    pub path: PathBuf,
    pub len: u64,
    pub mtime_nanos: u128,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct CrateCompileStep {
    pub crate_name: String,
    pub manifest_path: PathBuf,
    pub manifest_dir: PathBuf,
    pub src_path: PathBuf,
    pub is_cdylib: bool,
    pub program: PathBuf,
    pub args: Vec<String>,
    pub env: Vec<(String, String)>,
    pub dep_info_path: Option<PathBuf>,
    pub output_filenames: Vec<PathBuf>,
    pub externs: Vec<(String, PathBuf)>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct HotBuildPlan {
    pub signature: String,
    pub cwd: PathBuf,
    pub target_cdylib_crate: Option<String>,
    pub lockfile_stamp: Option<FileStampEntry>,
    pub manifest_stamps: Vec<FileStampEntry>,
    pub steps: Vec<CrateCompileStep>,
}

#[derive(Debug)]
pub(crate) enum FastBuildOutcome {
    /// Compiled dirty crates and atomically staged the `cdylib` directly in `stage_dir`.
    BuiltAndStaged {
        elapsed: Duration,
        staged_path: PathBuf,
    },
    /// Direct `rustc` reported a genuine source-level compile error with structured diagnostics.
    CompileFailed(ParsedBuildDiagnostics),
    /// Plan was stale, incomplete for the edited files, or hit a non-source failure; fall back to Cargo.
    PlanMiss,
}

/// Computes a deterministic signature for a resolved hot-reload Cargo invocation so cached plans
/// never mix across different target dirs, patch overrides, profiles, or host platform builds.
pub(crate) fn compute_plan_signature(
    cwd: &Path,
    program: &Path,
    args: &[String],
    env: &[(String, String)],
    fast_hot_compile: bool,
) -> String {
    let mut hash = FNV1A_OFFSET_BASIS;
    hash = fnv1a_str(hash, &cwd.to_string_lossy());
    hash = fnv1a_str(hash, &program.to_string_lossy());
    for arg in args {
        // Ignore verbosity and message-format flags that do not affect build semantics.
        if arg == "-v" || arg == "-vv" || arg == "--verbose" || arg.starts_with("--message-format=")
        {
            continue;
        }
        hash = fnv1a_str(hash, arg);
    }
    let mut sorted_env: Vec<(&str, &str)> =
        env.iter().map(|(k, v)| (k.as_str(), v.as_str())).collect();
    sorted_env.sort();
    for (k, v) in sorted_env {
        hash = fnv1a_str(hash, k);
        hash = fnv1a_str(hash, v);
    }
    hash = fnv1a_str(hash, PLATFORM_BUILD_ID);
    hash = fnv1a_str(hash, PLATFORM_RUSTC_VERSION);
    hash = fnv1a_str(hash, if fast_hot_compile { "fast:1" } else { "fast:0" });
    format!("{hash:016x}")
}

fn fnv1a_str(mut hash: u64, s: &str) -> u64 {
    for &b in s.as_bytes() {
        hash ^= u64::from(b);
        hash = hash.wrapping_mul(FNV1A_PRIME);
    }
    hash ^= 0xff;
    hash.wrapping_mul(FNV1A_PRIME)
}

fn stamp_file(path: &Path) -> Option<FileStampEntry> {
    let meta = fs::metadata(path).ok()?;
    let mtime_nanos = meta
        .modified()
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    Some(FileStampEntry {
        path: path.to_path_buf(),
        len: meta.len(),
        mtime_nanos,
    })
}

fn stamp_matches(entry: &FileStampEntry) -> bool {
    stamp_file(&entry.path)
        .is_some_and(|cur| cur.len == entry.len && cur.mtime_nanos == entry.mtime_nanos)
}

fn find_cargo_lock(start_dir: &Path) -> Option<PathBuf> {
    let mut dir = Some(start_dir);
    for _ in 0..8 {
        let Some(cur) = dir else {
            break;
        };
        let candidate = cur.join("Cargo.lock");
        if candidate.is_file() {
            return Some(candidate);
        }
        dir = cur.parent();
    }
    None
}

/// Resolves the directory where cached plans and fast incremental artifacts are stored.
pub(crate) fn plan_cache_dir_for_build(
    cwd: &Path,
    args: &[String],
    hot_target_dir: Option<&Path>,
) -> PathBuf {
    if let Some(dir) = hot_target_dir {
        return dir.to_path_buf();
    }
    let mut iter = args.iter();
    while let Some(arg) = iter.next() {
        if arg == "--" {
            break;
        }
        if let Some(val) = arg.strip_prefix("--target-dir=") {
            let p = Path::new(val);
            return if p.is_relative() {
                cwd.join(p)
            } else {
                p.to_path_buf()
            };
        }
        if arg == "--target-dir"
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
    cwd.join("target")
}

fn plan_file_path(cache_dir: &Path, signature: &str) -> PathBuf {
    cache_dir.join(format!(
        ".gedk-hot-plan-v{PLAN_FORMAT_VERSION}-{signature}.json"
    ))
}

fn fast_incr_dir_path(cache_dir: &Path) -> PathBuf {
    cache_dir.join(".gedk-hot-incr")
}

#[derive(Debug, Clone)]
struct ArtifactMeta {
    manifest_path: PathBuf,
    src_path: PathBuf,
    filenames: Vec<PathBuf>,
}

/// Extracts `HotBuildPlan` steps from a successful `cargo build -vv --message-format=json` run.
pub(crate) fn capture_plan_from_cargo_output(
    signature: String,
    cwd: &Path,
    stdout: &str,
    stderr: &str,
    expected_output_path: &Path,
) -> Option<HotBuildPlan> {
    let mut artifacts_by_key: BTreeMap<(String, bool), ArtifactMeta> = BTreeMap::new();
    let mut artifacts_by_manifest: BTreeMap<(PathBuf, bool), ArtifactMeta> = BTreeMap::new();

    for raw_line in stdout.lines() {
        let trimmed = raw_line.trim();
        if !trimmed.starts_with('{') {
            continue;
        }
        let Ok(obj) = parse_json(trimmed) else {
            continue;
        };
        if obj.str_field("reason") != Some("compiler-artifact") {
            continue;
        }
        let Some(target) = obj.get("target") else {
            continue;
        };
        let Some(raw_name) = target.str_field("name") else {
            continue;
        };
        let crate_name = raw_name.replace('-', "_");
        let Some(manifest_str) = obj.str_field("manifest_path") else {
            continue;
        };
        let Some(src_str) = target.str_field("src_path") else {
            continue;
        };
        let crate_types: Vec<&str> = target
            .get("crate_types")
            .and_then(JsonVal::as_array)
            .map(|arr| arr.iter().filter_map(JsonVal::as_str).collect())
            .unwrap_or_default();
        if crate_types.contains(&"proc-macro") {
            continue;
        }
        let is_cdylib = crate_types.contains(&"cdylib");
        if crate_types.contains(&"bin") && !is_cdylib {
            continue;
        }
        let filenames: Vec<PathBuf> = obj
            .get("filenames")
            .and_then(JsonVal::as_array)
            .map(|arr| {
                arr.iter()
                    .filter_map(JsonVal::as_str)
                    .map(PathBuf::from)
                    .collect()
            })
            .unwrap_or_default();

        let meta = ArtifactMeta {
            manifest_path: normalize_path(Path::new(manifest_str)),
            src_path: normalize_path(Path::new(src_str)),
            filenames,
        };
        artifacts_by_manifest.insert((meta.manifest_path.clone(), is_cdylib), meta.clone());
        artifacts_by_key.insert((crate_name, is_cdylib), meta);
    }

    let mut steps: Vec<CrateCompileStep> = Vec::new();
    for line in stderr.lines() {
        let Some((env, program, args)) = parse_cargo_running_command(line) else {
            continue;
        };
        if !is_rustc_program(&program) {
            continue;
        }
        let Some(crate_name) = extract_flag_value(&args, "--crate-name") else {
            continue;
        };
        if crate_name == "build_script_build" || crate_name == "build_script_main" {
            continue;
        }
        let crate_types = extract_all_flag_values(&args, "--crate-type");
        if crate_types.iter().any(|t| t == "proc-macro") {
            continue;
        }
        let is_cdylib = crate_types.iter().any(|t| t == "cdylib");
        // Ignore bin/test targets when recording hot library compilation steps.
        if crate_types.iter().any(|t| t == "bin") && !is_cdylib {
            continue;
        }

        let env_manifest = env
            .iter()
            .find(|(k, _)| k == "CARGO_MANIFEST_PATH")
            .map(|(_, v)| normalize_path(Path::new(v)));
        let env_manifest_dir = env
            .iter()
            .find(|(k, _)| k == "CARGO_MANIFEST_DIR")
            .map(|(_, v)| normalize_path(Path::new(v)));

        let artifact = env_manifest
            .as_ref()
            .and_then(|mp| artifacts_by_manifest.get(&(mp.clone(), is_cdylib)))
            .or_else(|| artifacts_by_key.get(&(crate_name.clone(), is_cdylib)));

        let manifest_path = artifact
            .map(|a| a.manifest_path.clone())
            .or(env_manifest)
            .or_else(|| env_manifest_dir.as_ref().map(|d| d.join("Cargo.toml")));
        let Some(manifest_path) = manifest_path else {
            continue;
        };
        let manifest_dir = env_manifest_dir.unwrap_or_else(|| {
            manifest_path
                .parent()
                .map(Path::to_path_buf)
                .unwrap_or_else(|| cwd.to_path_buf())
        });
        let src_path = artifact
            .map(|a| a.src_path.clone())
            .or_else(|| extract_source_arg(&args, cwd))
            .unwrap_or_else(|| manifest_dir.join("src/lib.rs"));

        let out_dir = extract_flag_value(&args, "--out-dir").map(|s| {
            let p = Path::new(&s);
            normalize_path(&if p.is_relative() {
                cwd.join(p)
            } else {
                p.to_path_buf()
            })
        });
        let extra_filename = extract_codegen_value(&args, "extra-filename").unwrap_or_default();
        let dep_info_path = out_dir.as_ref().map(|dir| {
            let with_extra = dir.join(format!("{crate_name}{extra_filename}.d"));
            if with_extra.is_file() {
                return with_extra;
            }
            let plain = dir.join(format!("{crate_name}.d"));
            if plain.is_file() {
                return plain;
            }
            with_extra
        });

        let output_filenames = artifact
            .map(|a| a.filenames.iter().map(|p| normalize_path(p)).collect())
            .unwrap_or_default();
        let externs = extract_externs(&args, cwd);

        let step = CrateCompileStep {
            crate_name,
            manifest_path: normalize_path(&manifest_path),
            manifest_dir: normalize_path(&manifest_dir),
            src_path: normalize_path(&src_path),
            is_cdylib,
            program,
            args,
            env,
            dep_info_path,
            output_filenames,
            externs,
        };
        if let Some(slot) = steps
            .iter_mut()
            .find(|s| s.crate_name == step.crate_name && s.is_cdylib == step.is_cdylib)
        {
            *slot = step;
        } else {
            steps.push(step);
        }
    }

    if steps.is_empty() {
        return None;
    }

    let norm_expected = normalize_path(expected_output_path);
    let target_cdylib_crate = steps
        .iter()
        .find(|s| {
            s.is_cdylib
                && s.output_filenames
                    .iter()
                    .any(|f| normalize_path(f) == norm_expected)
        })
        .or_else(|| steps.iter().rev().find(|s| s.is_cdylib))
        .map(|s| s.crate_name.clone());

    let lockfile_stamp = find_cargo_lock(cwd).and_then(|p| stamp_file(&p));
    let manifest_stamps = collect_manifest_stamps(&steps);

    Some(HotBuildPlan {
        signature,
        cwd: normalize_path(cwd),
        target_cdylib_crate,
        lockfile_stamp,
        manifest_stamps,
        steps,
    })
}

fn collect_manifest_stamps(steps: &[CrateCompileStep]) -> Vec<FileStampEntry> {
    let mut seen = BTreeSet::new();
    let mut stamps = Vec::new();
    for step in steps {
        if seen.insert(step.manifest_path.clone())
            && let Some(entry) = stamp_file(&step.manifest_path)
        {
            stamps.push(entry);
        }
    }
    stamps
}

impl HotBuildPlan {
    /// Merges newly captured steps (from a fallback Cargo run) into this plan when signatures match.
    pub(crate) fn merge(&mut self, newer: HotBuildPlan) {
        if self.signature != newer.signature {
            *self = newer;
            return;
        }
        self.cwd = newer.cwd;
        if newer.target_cdylib_crate.is_some() {
            self.target_cdylib_crate = newer.target_cdylib_crate;
        }
        if newer.lockfile_stamp.is_some() {
            self.lockfile_stamp = newer.lockfile_stamp;
        }
        for step in newer.steps {
            if let Some(slot) = self
                .steps
                .iter_mut()
                .find(|s| s.crate_name == step.crate_name && s.is_cdylib == step.is_cdylib)
            {
                *slot = step;
            } else {
                self.steps.push(step);
            }
        }
        self.manifest_stamps = collect_manifest_stamps(&self.steps);
    }

    /// Saves this plan atomically to `cache_dir`.
    pub(crate) fn save_to_cache(&self, cache_dir: &Path) {
        if fs::create_dir_all(cache_dir).is_err() {
            return;
        }
        let dst = plan_file_path(cache_dir, &self.signature);
        let tmp = cache_dir.join(format!(
            ".gedk-hot-plan-{}-{}.tmp",
            self.signature,
            std::process::id()
        ));
        let json = self.to_json();
        if fs::write(&tmp, json).is_ok() {
            if fs::rename(&tmp, &dst).is_err() {
                let _ = fs::remove_file(&tmp);
            }
        } else {
            let _ = fs::remove_file(&tmp);
        }
    }

    /// Loads a persisted plan matching `signature` from `cache_dir`, if present and valid.
    pub(crate) fn load_from_cache(cache_dir: &Path, signature: &str) -> Option<Self> {
        let path = plan_file_path(cache_dir, signature);
        let raw = fs::read_to_string(&path).ok()?;
        let plan = Self::from_json(&raw)?;
        (plan.signature == signature).then_some(plan)
    }

    /// Removes any persisted plan file for `signature` from `cache_dir`.
    pub(crate) fn remove_from_cache(cache_dir: &Path, signature: &str) {
        let _ = fs::remove_file(plan_file_path(cache_dir, signature));
    }

    /// Pre-populates the fast incremental cache (`fast_incr_dir_path(cache_dir)`) for all steps in
    /// this plan when it is still empty, so even the first live edit hits a warm `-O0` incremental
    /// cache.
    pub(crate) fn warm_fast_incremental_cache(&self, cache_dir: &Path, fast_hot_compile: bool) {
        if !fast_hot_compile {
            return;
        }
        let incr_dir = fast_incr_dir_path(cache_dir);
        let already_populated = fs::read_dir(&incr_dir)
            .ok()
            .and_then(|mut it| it.next())
            .is_some();
        if already_populated {
            return;
        }
        if fs::create_dir_all(&incr_dir).is_err() {
            return;
        }
        let Some(ref target_cdylib_name) = self.target_cdylib_crate else {
            return;
        };
        let Some(target_idx) = self
            .steps
            .iter()
            .position(|s| s.is_cdylib && &s.crate_name == target_cdylib_name)
        else {
            return;
        };
        let all_indices: BTreeSet<usize> = (0..self.steps.len()).collect();
        let Some(ordered) = self.topo_order_dirty_subgraph(&all_indices, target_idx) else {
            return;
        };
        let warm_tmp = cache_dir.join(format!(".gedk-warm-{}.tmp", std::process::id()));
        for idx in ordered {
            let step = &self.steps[idx];
            let fast_args = if idx == target_idx {
                build_fast_rustc_args(
                    &step.args,
                    true,
                    &incr_dir,
                    Some((&warm_tmp, step.dep_info_path.as_deref())),
                )
            } else {
                build_fast_rustc_args(&step.args, true, &incr_dir, None)
            };
            let mut cmd = Command::new(&step.program);
            cmd.args(&fast_args).current_dir(&self.cwd);
            cmd.env_remove("RUSTC_WRAPPER");
            cmd.env_remove("RUSTC_WORKSPACE_WRAPPER");
            for (k, v) in &step.env {
                if k == "RUSTC_WRAPPER" || k == "RUSTC_WORKSPACE_WRAPPER" {
                    continue;
                }
                cmd.env(k, v);
            }
            let Ok(out) = cmd.output() else {
                break;
            };
            if !out.status.success() {
                break;
            }
        }
        let _ = fs::remove_file(&warm_tmp);
    }

    /// Attempts to rebuild ONLY the dirty crates directly via `rustc` and link the final `cdylib`
    /// straight into `stage_dir`.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn try_execute_fast(
        &self,
        changed_abs_files: &[PathBuf],
        expected_output_path: &Path,
        stage_dir: &Path,
        stage_seq: u64,
        cache_dir: &Path,
        fast_hot_compile: bool,
        target_dir_for_diagnostics: &Path,
    ) -> FastBuildOutcome {
        if changed_abs_files.is_empty() {
            return FastBuildOutcome::PlanMiss;
        }
        let Some(ref target_cdylib_name) = self.target_cdylib_crate else {
            return FastBuildOutcome::PlanMiss;
        };
        let Some(target_idx) = self
            .steps
            .iter()
            .position(|s| s.is_cdylib && &s.crate_name == target_cdylib_name)
        else {
            return FastBuildOutcome::PlanMiss;
        };

        // 1. Validate Cargo.lock and all recorded Cargo.toml manifests are unchanged.
        if let Some(ref lock_stamp) = self.lockfile_stamp
            && !stamp_matches(lock_stamp)
        {
            return FastBuildOutcome::PlanMiss;
        }
        for stamp in &self.manifest_stamps {
            if !stamp_matches(stamp) {
                return FastBuildOutcome::PlanMiss;
            }
        }

        // 2. Map every changed file to its owning recorded crate(s).
        let Some(direct_dirty) = self.resolve_dirty_step_indices(changed_abs_files) else {
            return FastBuildOutcome::PlanMiss;
        };
        if direct_dirty.is_empty() {
            return FastBuildOutcome::PlanMiss;
        }

        // 3. Compute reverse-dependency closure from dirty crates up to `target_idx`, in topological order.
        let Some(ordered_dirty) = self.topo_order_dirty_subgraph(&direct_dirty, target_idx) else {
            return FastBuildOutcome::PlanMiss;
        };

        // 4. Verify all external `--extern` artifacts not being rebuilt in this run still exist.
        let rebuilt_outputs: BTreeSet<PathBuf> = ordered_dirty
            .iter()
            .flat_map(|&idx| self.steps[idx].output_filenames.iter().cloned())
            .collect();
        for &idx in &ordered_dirty {
            for (_, ext_path) in &self.steps[idx].externs {
                if !rebuilt_outputs.contains(ext_path) && !ext_path.is_file() {
                    return FastBuildOutcome::PlanMiss;
                }
            }
        }

        let incr_dir = fast_incr_dir_path(cache_dir);
        if fast_hot_compile && fs::create_dir_all(&incr_dir).is_err() {
            return FastBuildOutcome::PlanMiss;
        }

        // 5. Execute dirty crates directly via `rustc`.
        let start = Instant::now();
        let mut final_staged_path: Option<PathBuf> = None;

        for &idx in &ordered_dirty {
            let step = &self.steps[idx];
            let is_final_cdylib = idx == target_idx;

            let (staged_pair, fast_args) = if is_final_cdylib {
                let Ok((tmp, dst)) =
                    allocate_staged_library_paths(expected_output_path, stage_dir, stage_seq)
                else {
                    return FastBuildOutcome::PlanMiss;
                };
                let args = build_fast_rustc_args(
                    &step.args,
                    fast_hot_compile,
                    &incr_dir,
                    Some((&tmp, step.dep_info_path.as_deref())),
                );
                (Some((tmp, dst)), args)
            } else {
                let args = build_fast_rustc_args(&step.args, fast_hot_compile, &incr_dir, None);
                (None, args)
            };

            let mut cmd = Command::new(&step.program);
            cmd.args(&fast_args).current_dir(&self.cwd);
            cmd.env_remove("RUSTC_WRAPPER");
            cmd.env_remove("RUSTC_WORKSPACE_WRAPPER");
            for (k, v) in &step.env {
                if k == "RUSTC_WRAPPER" || k == "RUSTC_WORKSPACE_WRAPPER" {
                    continue;
                }
                cmd.env(k, v);
            }

            let Ok(out) = cmd.output() else {
                if let Some((tmp, _)) = &staged_pair {
                    let _ = fs::remove_file(tmp);
                }
                return FastBuildOutcome::PlanMiss;
            };

            if !out.status.success() {
                if let Some((tmp, _)) = &staged_pair {
                    let _ = fs::remove_file(tmp);
                }
                let stderr = String::from_utf8_lossy(&out.stderr);
                let (parsed, has_structured_error) = parse_rustc_json_diagnostics(
                    &stderr,
                    Some(&step.manifest_path),
                    &self.cwd,
                    target_dir_for_diagnostics,
                );
                if has_structured_error {
                    return FastBuildOutcome::CompileFailed(parsed);
                }
                return FastBuildOutcome::PlanMiss;
            }

            if let Some((tmp, dst)) = staged_pair {
                if !tmp.is_file() {
                    return FastBuildOutcome::PlanMiss;
                }
                if fs::rename(&tmp, &dst).is_err() {
                    let _ = fs::remove_file(&tmp);
                    return FastBuildOutcome::PlanMiss;
                }
                final_staged_path = Some(dst);
            }
        }

        let Some(staged_path) = final_staged_path else {
            return FastBuildOutcome::PlanMiss;
        };
        FastBuildOutcome::BuiltAndStaged {
            elapsed: start.elapsed(),
            staged_path,
        }
    }

    fn resolve_dirty_step_indices(&self, changed_abs_files: &[PathBuf]) -> Option<BTreeSet<usize>> {
        let mut dep_files_per_step: Vec<Option<BTreeSet<PathBuf>>> =
            Vec::with_capacity(self.steps.len());
        for step in &self.steps {
            let parsed = step
                .dep_info_path
                .as_deref()
                .and_then(|p| parse_dep_info_files(p, &self.cwd));
            dep_files_per_step.push(parsed);
        }

        let mut dirty = BTreeSet::new();
        for changed in changed_abs_files {
            let norm_changed = normalize_path(changed);
            let mut matched_by_dep = false;
            for (idx, deps_opt) in dep_files_per_step.iter().enumerate() {
                if let Some(deps) = deps_opt
                    && deps.contains(&norm_changed)
                {
                    dirty.insert(idx);
                    matched_by_dep = true;
                }
            }
            if matched_by_dep {
                continue;
            }

            // Fallback for newly created files not yet in `.d`: choose the recorded crate with the
            // most specific (longest) `manifest_dir` prefix containing `norm_changed`.
            let best = self
                .steps
                .iter()
                .enumerate()
                .filter(|(_, step)| norm_changed.starts_with(&step.manifest_dir))
                .max_by_key(|(_, step)| step.manifest_dir.as_os_str().len());
            if let Some((idx, _)) = best {
                dirty.insert(idx);
            } else {
                // An edited file belongs to a crate not yet recorded in this plan.
                return None;
            }
        }
        Some(dirty)
    }

    fn topo_order_dirty_subgraph(
        &self,
        direct_dirty: &BTreeSet<usize>,
        target_idx: usize,
    ) -> Option<Vec<usize>> {
        let n = self.steps.len();
        // Build directed edges: dep -> dependent (step `u` must build before `v`).
        let mut dependents: Vec<Vec<usize>> = vec![Vec::new(); n];
        for (v, step_v) in self.steps.iter().enumerate() {
            for (ext_name, ext_path) in &step_v.externs {
                for (u, step_u) in self.steps.iter().enumerate() {
                    if u == v || step_u.is_cdylib {
                        continue;
                    }
                    let path_match = step_u.output_filenames.iter().any(|f| f == ext_path);
                    let name_match = &step_u.crate_name == ext_name;
                    if (path_match || name_match) && !dependents[u].contains(&v) {
                        dependents[u].push(v);
                    }
                }
            }
        }

        // Forward BFS from `direct_dirty` to find all affected crates.
        let mut dirty_set = BTreeSet::new();
        let mut queue = VecDeque::new();
        for &idx in direct_dirty {
            if dirty_set.insert(idx) {
                queue.push_back(idx);
            }
        }
        while let Some(u) = queue.pop_front() {
            for &v in &dependents[u] {
                if dirty_set.insert(v) {
                    queue.push_back(v);
                }
            }
        }

        if !dirty_set.contains(&target_idx) {
            return None;
        }

        // Kahn's topological sort over `dirty_set`.
        let mut indegree: BTreeMap<usize, usize> = dirty_set.iter().map(|&u| (u, 0)).collect();
        for &u in &dirty_set {
            for &v in &dependents[u] {
                if let Some(deg) = indegree.get_mut(&v) {
                    *deg += 1;
                }
            }
        }

        let mut ready: BTreeSet<usize> = indegree
            .iter()
            .filter_map(|(&u, &deg)| (deg == 0).then_some(u))
            .collect();
        let mut ordered = Vec::with_capacity(dirty_set.len());
        while let Some(u) = ready.pop_first() {
            ordered.push(u);
            for &v in &dependents[u] {
                if let Some(deg) = indegree.get_mut(&v) {
                    *deg -= 1;
                    if *deg == 0 {
                        ready.insert(v);
                    }
                }
            }
        }

        if ordered.len() != dirty_set.len() {
            return None;
        }
        Some(ordered)
    }

    fn to_json(&self) -> String {
        let mut out = String::with_capacity(4096);
        out.push_str("{\"version\":");
        out.push_str(&PLAN_FORMAT_VERSION.to_string());
        out.push_str(",\"signature\":");
        push_json_string(&mut out, &self.signature);
        out.push_str(",\"cwd\":");
        push_json_string(&mut out, &self.cwd.to_string_lossy());
        out.push_str(",\"target_cdylib_crate\":");
        match &self.target_cdylib_crate {
            Some(c) => push_json_string(&mut out, c),
            None => out.push_str("null"),
        }
        out.push_str(",\"lockfile_stamp\":");
        match &self.lockfile_stamp {
            Some(s) => push_stamp_json(&mut out, s),
            None => out.push_str("null"),
        }
        out.push_str(",\"manifest_stamps\":[");
        for (i, s) in self.manifest_stamps.iter().enumerate() {
            if i > 0 {
                out.push(',');
            }
            push_stamp_json(&mut out, s);
        }
        out.push_str("],\"steps\":[");
        for (i, step) in self.steps.iter().enumerate() {
            if i > 0 {
                out.push(',');
            }
            out.push_str("{\"crate_name\":");
            push_json_string(&mut out, &step.crate_name);
            out.push_str(",\"manifest_path\":");
            push_json_string(&mut out, &step.manifest_path.to_string_lossy());
            out.push_str(",\"manifest_dir\":");
            push_json_string(&mut out, &step.manifest_dir.to_string_lossy());
            out.push_str(",\"src_path\":");
            push_json_string(&mut out, &step.src_path.to_string_lossy());
            out.push_str(",\"is_cdylib\":");
            out.push_str(if step.is_cdylib { "true" } else { "false" });
            out.push_str(",\"program\":");
            push_json_string(&mut out, &step.program.to_string_lossy());
            out.push_str(",\"args\":[");
            for (j, a) in step.args.iter().enumerate() {
                if j > 0 {
                    out.push(',');
                }
                push_json_string(&mut out, a);
            }
            out.push_str("],\"env\":[");
            for (j, (k, v)) in step.env.iter().enumerate() {
                if j > 0 {
                    out.push(',');
                }
                out.push('[');
                push_json_string(&mut out, k);
                out.push(',');
                push_json_string(&mut out, v);
                out.push(']');
            }
            out.push_str("],\"dep_info_path\":");
            match &step.dep_info_path {
                Some(p) => push_json_string(&mut out, &p.to_string_lossy()),
                None => out.push_str("null"),
            }
            out.push_str(",\"output_filenames\":[");
            for (j, f) in step.output_filenames.iter().enumerate() {
                if j > 0 {
                    out.push(',');
                }
                push_json_string(&mut out, &f.to_string_lossy());
            }
            out.push_str("],\"externs\":[");
            for (j, (name, path)) in step.externs.iter().enumerate() {
                if j > 0 {
                    out.push(',');
                }
                out.push('[');
                push_json_string(&mut out, name);
                out.push(',');
                push_json_string(&mut out, &path.to_string_lossy());
                out.push(']');
            }
            out.push_str("]}");
        }
        out.push_str("]}");
        out
    }

    fn from_json(raw: &str) -> Option<Self> {
        let obj = parse_json(raw).ok()?;
        let version = obj
            .get("version")
            .and_then(JsonVal::as_f64)
            .map(|v| v as u64)?;
        if version != PLAN_FORMAT_VERSION {
            return None;
        }
        let signature = obj.str_field("signature")?.to_string();
        let cwd = PathBuf::from(obj.str_field("cwd")?);
        let target_cdylib_crate = obj.str_field("target_cdylib_crate").map(str::to_string);
        let lockfile_stamp = obj.get("lockfile_stamp").and_then(parse_stamp_json);
        let manifest_stamps = obj
            .get("manifest_stamps")
            .and_then(JsonVal::as_array)?
            .iter()
            .filter_map(parse_stamp_json)
            .collect();

        let raw_steps = obj.get("steps").and_then(JsonVal::as_array)?;
        let mut steps = Vec::with_capacity(raw_steps.len());
        for s in raw_steps {
            let crate_name = s.str_field("crate_name")?.to_string();
            let manifest_path = PathBuf::from(s.str_field("manifest_path")?);
            let manifest_dir = PathBuf::from(s.str_field("manifest_dir")?);
            let src_path = PathBuf::from(s.str_field("src_path")?);
            let is_cdylib = s.get("is_cdylib").and_then(JsonVal::as_bool)?;
            let program = PathBuf::from(s.str_field("program")?);
            let args = s
                .get("args")
                .and_then(JsonVal::as_array)?
                .iter()
                .filter_map(|v| v.as_str().map(str::to_string))
                .collect();
            let env = s
                .get("env")
                .and_then(JsonVal::as_array)?
                .iter()
                .filter_map(|pair| {
                    let arr = pair.as_array()?;
                    Some((
                        arr.first()?.as_str()?.to_string(),
                        arr.get(1)?.as_str()?.to_string(),
                    ))
                })
                .collect();
            let dep_info_path = s.str_field("dep_info_path").map(PathBuf::from);
            let output_filenames = s
                .get("output_filenames")
                .and_then(JsonVal::as_array)?
                .iter()
                .filter_map(|v| v.as_str().map(PathBuf::from))
                .collect();
            let externs = s
                .get("externs")
                .and_then(JsonVal::as_array)?
                .iter()
                .filter_map(|pair| {
                    let arr = pair.as_array()?;
                    Some((
                        arr.first()?.as_str()?.to_string(),
                        PathBuf::from(arr.get(1)?.as_str()?),
                    ))
                })
                .collect();
            steps.push(CrateCompileStep {
                crate_name,
                manifest_path,
                manifest_dir,
                src_path,
                is_cdylib,
                program,
                args,
                env,
                dep_info_path,
                output_filenames,
                externs,
            });
        }

        Some(Self {
            signature,
            cwd,
            target_cdylib_crate,
            lockfile_stamp,
            manifest_stamps,
            steps,
        })
    }
}

fn push_stamp_json(out: &mut String, stamp: &FileStampEntry) {
    out.push_str("{\"path\":");
    push_json_string(out, &stamp.path.to_string_lossy());
    out.push_str(",\"len\":");
    push_json_string(out, &stamp.len.to_string());
    out.push_str(",\"mtime_nanos\":");
    push_json_string(out, &stamp.mtime_nanos.to_string());
    out.push('}');
}

fn parse_stamp_json(val: &JsonVal) -> Option<FileStampEntry> {
    let path = PathBuf::from(val.str_field("path")?);
    let len = val.str_field("len")?.parse::<u64>().ok()?;
    let mtime_nanos = val.str_field("mtime_nanos")?.parse::<u128>().ok()?;
    Some(FileStampEntry {
        path,
        len,
        mtime_nanos,
    })
}

fn push_json_string(out: &mut String, s: &str) {
    out.push('"');
    for ch in s.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 => {
                out.push_str(&format!("\\u{:04x}", c as u32));
            }
            other => out.push(other),
        }
    }
    out.push('"');
}

/// Rewrites recorded `rustc` arguments for sub-300ms direct hot-reload compilation.
pub(crate) fn build_fast_rustc_args(
    orig_args: &[String],
    fast_hot_compile: bool,
    incr_dir: &Path,
    direct_staged_output: Option<(&Path, Option<&Path>)>,
) -> Vec<String> {
    let mut out = Vec::with_capacity(orig_args.len() + 12);
    let mut has_explicit_fast_linker = false;
    let mut explicit_linker_driver: Option<String> = None;

    let mut i = 0;
    while i < orig_args.len() {
        let arg = &orig_args[i];

        if arg == "-C" && i + 1 < orig_args.len() {
            let val = &orig_args[i + 1];
            if val.starts_with("linker=") {
                explicit_linker_driver = Some(val.trim_start_matches("linker=").to_string());
            }
            if val.contains("fuse-ld=") || val.contains("--ld-path=") {
                has_explicit_fast_linker = true;
            }
            if fast_hot_compile
                && (val.starts_with("opt-level=")
                    || val.starts_with("codegen-units=")
                    || val.starts_with("incremental=")
                    || val.starts_with("debuginfo="))
            {
                i += 2;
                continue;
            }
            if direct_staged_output.is_some() && val.starts_with("extra-filename=") {
                i += 2;
                continue;
            }
            out.push(arg.clone());
            out.push(val.clone());
            i += 2;
            continue;
        }

        if let Some(val) = arg.strip_prefix("-C") {
            if val.starts_with("linker=") {
                explicit_linker_driver = Some(val.trim_start_matches("linker=").to_string());
            }
            if val.contains("fuse-ld=") || val.contains("--ld-path=") {
                has_explicit_fast_linker = true;
            }
            if fast_hot_compile
                && (val.starts_with("opt-level=")
                    || val.starts_with("codegen-units=")
                    || val.starts_with("incremental=")
                    || val.starts_with("debuginfo="))
            {
                i += 1;
                continue;
            }
            if direct_staged_output.is_some() && val.starts_with("extra-filename=") {
                i += 1;
                continue;
            }
        }

        if arg == "--error-format" && i + 1 < orig_args.len() {
            i += 2;
            continue;
        }
        if arg.starts_with("--error-format=") || arg.starts_with("--json=") {
            i += 1;
            continue;
        }
        if arg == "--json" && i + 1 < orig_args.len() {
            i += 2;
            continue;
        }

        if let Some((staged_tmp, dep_info_opt)) = direct_staged_output {
            if arg == "--out-dir" && i + 1 < orig_args.len() {
                i += 2;
                continue;
            }
            if arg.starts_with("--out-dir=") {
                i += 1;
                continue;
            }
            if arg.starts_with("--emit=") {
                let emit = match dep_info_opt {
                    Some(dep) => format!(
                        "--emit=dep-info={},link={}",
                        dep.display(),
                        staged_tmp.display()
                    ),
                    None => format!("--emit=link={}", staged_tmp.display()),
                };
                out.push(emit);
                i += 1;
                continue;
            }
        }

        out.push(arg.clone());
        i += 1;
    }

    out.push("--error-format=json".to_string());

    if fast_hot_compile {
        out.push("-C".to_string());
        out.push("opt-level=0".to_string());
        out.push("-C".to_string());
        out.push("debuginfo=0".to_string());
        out.push("-C".to_string());
        out.push("codegen-units=256".to_string());
        out.push("-C".to_string());
        out.push(format!("incremental={}", incr_dir.display()));

        if direct_staged_output.is_some() && !has_explicit_fast_linker {
            append_auto_fast_linker_args(&mut out, explicit_linker_driver.as_deref());
        }
    }

    out
}

/// Auto-selects a fast ELF linker (`wild`, `mold`, or `lld`) on Linux when the user has not
/// configured one explicitly, avoiding GNU `ld`'s multi-hundred-millisecond link latency.
fn append_auto_fast_linker_args(args: &mut Vec<String>, explicit_driver: Option<&str>) {
    #[cfg(target_os = "linux")]
    {
        let driver_is_clang = explicit_driver.is_some_and(|d| {
            Path::new(d)
                .file_name()
                .and_then(|n| n.to_str())
                .is_some_and(|n| n.starts_with("clang"))
        });

        if let Some(wild) = find_executable_on_path("wild") {
            if driver_is_clang {
                args.push("-C".to_string());
                args.push(format!("link-arg=--ld-path={}", wild.display()));
                return;
            } else if explicit_driver.is_none() && find_executable_on_path("clang").is_some() {
                args.push("-C".to_string());
                args.push("linker=clang".to_string());
                args.push("-C".to_string());
                args.push(format!("link-arg=--ld-path={}", wild.display()));
                return;
            }
        }

        if let Some(mold) = find_executable_on_path("mold") {
            if driver_is_clang {
                args.push("-C".to_string());
                args.push(format!("link-arg=--ld-path={}", mold.display()));
                return;
            } else if explicit_driver.is_none() && find_executable_on_path("clang").is_some() {
                args.push("-C".to_string());
                args.push("linker=clang".to_string());
                args.push("-C".to_string());
                args.push(format!("link-arg=--ld-path={}", mold.display()));
                return;
            } else {
                args.push("-C".to_string());
                args.push("link-arg=-fuse-ld=mold".to_string());
                return;
            }
        }

        if find_executable_on_path("ld.lld").is_some() {
            args.push("-C".to_string());
            args.push("link-arg=-fuse-ld=lld".to_string());
        }
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = (args, explicit_driver);
    }
}

#[cfg(target_os = "linux")]
fn find_executable_on_path(name: &str) -> Option<PathBuf> {
    let path_var = std::env::var_os("PATH")?;
    for dir in std::env::split_paths(&path_var) {
        let candidate = dir.join(name);
        if candidate.is_file() {
            return Some(candidate);
        }
    }
    None
}

/// Parses a Cargo `-vv` `Running \`...\`` stderr line into `(env_pairs, program, args)`.
pub(crate) fn parse_cargo_running_command(
    line: &str,
) -> Option<(Vec<(String, String)>, PathBuf, Vec<String>)> {
    let trimmed = line.trim();
    let rest = trimmed.strip_prefix("Running `")?;
    let inner = rest.strip_suffix('`')?;

    let mut env = Vec::new();
    let mut cmd_str = inner;

    // Handle Windows `set KEY=VALUE&& ...` prefix emitted by Cargo on Windows hosts.
    while let Some(after_set) = cmd_str.strip_prefix("set ") {
        let Some((assignment, tail)) = after_set.split_once("&&") else {
            break;
        };
        if let Some((k, v)) = assignment.split_once('=')
            && is_env_key(k.trim())
        {
            env.push((k.trim().to_string(), v.to_string()));
            cmd_str = tail.trim_start();
        } else {
            break;
        }
    }

    let tokens = tokenize_shell_words(cmd_str)?;
    let mut idx = 0;
    while idx < tokens.len() {
        let tok = &tokens[idx];
        if let Some((k, v)) = tok.split_once('=')
            && is_env_key(k)
        {
            env.push((k.to_string(), v.to_string()));
            idx += 1;
            continue;
        }
        break;
    }

    if idx >= tokens.len() {
        return None;
    }

    let mut program = PathBuf::from(&tokens[idx]);
    let mut args: Vec<String> = tokens[idx + 1..].to_vec();

    // If a rustc wrapper (e.g. sccache) was still in front, unwrap to the real `rustc` binary.
    if !is_rustc_program(&program)
        && let Some(first_arg) = args.first()
        && is_rustc_program(Path::new(first_arg))
    {
        program = PathBuf::from(args.remove(0));
    }

    Some((env, program, args))
}

fn is_env_key(s: &str) -> bool {
    let mut chars = s.chars();
    let Some(first) = chars.next() else {
        return false;
    };
    (first.is_ascii_alphabetic() || first == '_')
        && chars.all(|c| c.is_ascii_alphanumeric() || c == '_')
}

fn is_rustc_program(path: &Path) -> bool {
    path.file_name()
        .and_then(|n| n.to_str())
        .is_some_and(|n| n.eq_ignore_ascii_case("rustc") || n.eq_ignore_ascii_case("rustc.exe"))
}

/// Tokenizes POSIX shell-quoted words as formatted by Cargo's `-vv` `Running \`...\`` output.
pub(crate) fn tokenize_shell_words(input: &str) -> Option<Vec<String>> {
    let mut words = Vec::new();
    let mut current = String::new();
    let mut has_token = false;
    let mut in_single = false;
    let mut in_double = false;
    let mut chars = input.chars().peekable();

    while let Some(ch) = chars.next() {
        if in_single {
            if ch == '\'' {
                in_single = false;
            } else {
                current.push(ch);
            }
            continue;
        }
        if in_double {
            match ch {
                '"' => in_double = false,
                '\\' => {
                    if let Some(&next) = chars.peek()
                        && matches!(next, '"' | '\\' | '$' | '`' | '\n')
                    {
                        current.push(chars.next().unwrap());
                    } else {
                        current.push('\\');
                    }
                }
                other => current.push(other),
            }
            continue;
        }
        match ch {
            '\'' => {
                in_single = true;
                has_token = true;
            }
            '"' => {
                in_double = true;
                has_token = true;
            }
            '\\' => {
                has_token = true;
                if let Some(next) = chars.next() {
                    current.push(next);
                }
            }
            c if c.is_whitespace() => {
                if has_token {
                    words.push(std::mem::take(&mut current));
                    has_token = false;
                }
            }
            other => {
                current.push(other);
                has_token = true;
            }
        }
    }

    if in_single || in_double {
        return None;
    }
    if has_token {
        words.push(current);
    }
    Some(words)
}

/// Parses a `rustc`-emitted Makefile `.d` dep-info file into normalized absolute dependency paths.
pub(crate) fn parse_dep_info_files(dep_info_path: &Path, cwd: &Path) -> Option<BTreeSet<PathBuf>> {
    let raw = fs::read_to_string(dep_info_path).ok()?;
    let mut deps = BTreeSet::new();

    for line in raw.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        // Format: `<target>: <dep1> <dep2> ...` (ignore lines with no deps after `:`).
        let Some((_, rhs)) = split_dep_info_colon(trimmed) else {
            continue;
        };
        let rhs = rhs.trim();
        if rhs.is_empty() {
            continue;
        }
        for tok in split_dep_info_tokens(rhs) {
            let p = Path::new(&tok);
            let abs = if p.is_relative() {
                cwd.join(p)
            } else {
                p.to_path_buf()
            };
            deps.insert(normalize_path(&abs));
        }
    }
    Some(deps)
}

fn split_dep_info_colon(line: &str) -> Option<(&str, &str)> {
    let bytes = line.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'\\' {
            i += 2;
            continue;
        }
        if bytes[i] == b':' {
            // Avoid splitting on Windows drive letter `C:\...` when followed by `\` or `/`.
            let next = bytes.get(i + 1).copied();
            if i == 1 && matches!(next, Some(b'\\' | b'/')) {
                i += 1;
                continue;
            }
            return Some((&line[..i], &line[i + 1..]));
        }
        i += 1;
    }
    None
}

fn split_dep_info_tokens(rhs: &str) -> Vec<String> {
    let mut tokens = Vec::new();
    let mut cur = String::new();
    let mut chars = rhs.chars().peekable();
    while let Some(ch) = chars.next() {
        if ch == '\\'
            && let Some(&next) = chars.peek()
            && (next == ' ' || next == '\\' || next == '#')
        {
            cur.push(chars.next().unwrap());
            continue;
        }
        if ch.is_whitespace() {
            if !cur.is_empty() {
                tokens.push(std::mem::take(&mut cur));
            }
        } else {
            cur.push(ch);
        }
    }
    if !cur.is_empty() {
        tokens.push(cur);
    }
    tokens
}

fn extract_flag_value(args: &[String], flag: &str) -> Option<String> {
    let prefix = format!("{flag}=");
    let mut i = 0;
    while i < args.len() {
        if args[i] == flag && i + 1 < args.len() {
            return Some(args[i + 1].clone());
        }
        if let Some(val) = args[i].strip_prefix(&prefix) {
            return Some(val.to_string());
        }
        i += 1;
    }
    None
}

fn extract_all_flag_values(args: &[String], flag: &str) -> Vec<String> {
    let prefix = format!("{flag}=");
    let mut out = Vec::new();
    let mut i = 0;
    while i < args.len() {
        if args[i] == flag && i + 1 < args.len() {
            out.push(args[i + 1].clone());
            i += 2;
            continue;
        }
        if let Some(val) = args[i].strip_prefix(&prefix) {
            out.push(val.to_string());
        }
        i += 1;
    }
    out
}

fn extract_codegen_value(args: &[String], key: &str) -> Option<String> {
    let prefix = format!("{key}=");
    let compact_prefix = format!("-C{key}=");
    let mut i = 0;
    while i < args.len() {
        if args[i] == "-C" && i + 1 < args.len() {
            if let Some(val) = args[i + 1].strip_prefix(&prefix) {
                return Some(val.to_string());
            }
            i += 2;
            continue;
        }
        if let Some(val) = args[i].strip_prefix(&compact_prefix) {
            return Some(val.to_string());
        }
        i += 1;
    }
    None
}

fn extract_externs(args: &[String], cwd: &Path) -> Vec<(String, PathBuf)> {
    let mut out = Vec::new();
    let mut i = 0;
    while i < args.len() {
        let val = if args[i] == "--extern" && i + 1 < args.len() {
            i += 2;
            Some(args[i - 1].as_str())
        } else if let Some(v) = args[i].strip_prefix("--extern=") {
            i += 1;
            Some(v)
        } else {
            i += 1;
            None
        };
        if let Some(spec) = val
            && let Some((name, raw_path)) = spec.split_once('=')
        {
            // Strip optional `--extern noprelude:name=path` modifiers.
            let clean_name = name.rsplit_once(':').map(|(_, n)| n).unwrap_or(name);
            let p = Path::new(raw_path);
            let abs = if p.is_relative() {
                cwd.join(p)
            } else {
                p.to_path_buf()
            };
            out.push((clean_name.to_string(), normalize_path(&abs)));
        }
    }
    out
}

fn extract_source_arg(args: &[String], cwd: &Path) -> Option<PathBuf> {
    for arg in args {
        if !arg.starts_with('-') && arg.ends_with(".rs") {
            let p = Path::new(arg);
            return Some(normalize_path(&if p.is_relative() {
                cwd.join(p)
            } else {
                p.to_path_buf()
            }));
        }
    }
    None
}

pub(crate) fn normalize_path(path: &Path) -> PathBuf {
    if let Ok(canon) = fs::canonicalize(path) {
        return canon;
    }
    let mut out = PathBuf::new();
    for comp in path.components() {
        match comp {
            Component::CurDir => {}
            Component::ParentDir => {
                if !out.pop() {
                    out.push(comp.as_os_str());
                }
            }
            other => out.push(other.as_os_str()),
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_cargo_running_command_handles_quotes_env_and_wrapper() {
        let line = "     Running `CARGO=/usr/bin/cargo CARGO_PKG_NAME='my app' CARGO_MANIFEST_DIR=\"/tmp/my dir\" /home/u/.local/bin/sccache rustc --crate-name demo_hot --edition=2024 hot/src/lib.rs --crate-type cdylib --emit=dep-info,link -C opt-level=3`";
        let (env, prog, args) = parse_cargo_running_command(line).expect("parse running line");
        assert_eq!(prog, PathBuf::from("rustc"));
        assert!(
            env.iter()
                .any(|(k, v)| k == "CARGO_PKG_NAME" && v == "my app")
        );
        assert!(
            env.iter()
                .any(|(k, v)| k == "CARGO_MANIFEST_DIR" && v == "/tmp/my dir")
        );
        assert!(args.contains(&"demo_hot".to_string()));
        assert!(args.contains(&"cdylib".to_string()));
    }

    #[test]
    fn parse_cargo_running_command_handles_windows_set_prefix() {
        let line = "     Running `set CARGO_CRATE_NAME=demo_hot&& set CARGO_MANIFEST_DIR=C:\\work\\app&& rustc.exe --crate-name demo_hot src\\lib.rs`";
        let (env, prog, args) = parse_cargo_running_command(line).expect("parse windows line");
        assert_eq!(prog, PathBuf::from("rustc.exe"));
        assert!(
            env.iter()
                .any(|(k, v)| k == "CARGO_CRATE_NAME" && v == "demo_hot")
        );
        assert_eq!(args[0], "--crate-name");
    }

    #[test]
    fn build_fast_rustc_args_overrides_release_flags_and_preserves_abi_flags() {
        let orig: Vec<String> = [
            "--crate-name",
            "app_hot",
            "hot/src/lib.rs",
            "--error-format=json",
            "--json=diagnostic-rendered-ansi,artifacts",
            "--crate-type",
            "cdylib",
            "--emit=dep-info,link",
            "-C",
            "opt-level=3",
            "-C",
            "embed-bitcode=no",
            "-C",
            "debug-assertions=off",
            "-C",
            "metadata=abc123",
            "-C",
            "extra-filename=-abc123",
            "--out-dir",
            "/tmp/target/release/deps",
            "-C",
            "link-arg=-fuse-ld=mold",
        ]
        .into_iter()
        .map(String::from)
        .collect();

        let staged_tmp = Path::new("/tmp/stage/.libapp_hot.1-1-1.tmp");
        let dep_d = Path::new("/tmp/target/release/deps/app_hot.d");
        let incr = Path::new("/tmp/target/.gedk-hot-incr");
        let rewritten = build_fast_rustc_args(&orig, true, incr, Some((staged_tmp, Some(dep_d))));

        assert!(!rewritten.contains(&"opt-level=3".to_string()));
        assert!(rewritten.contains(&"opt-level=0".to_string()));
        assert!(rewritten.contains(&"debuginfo=0".to_string()));
        assert!(rewritten.contains(&"codegen-units=256".to_string()));
        assert!(rewritten.contains(&format!("incremental={}", incr.display())));
        // ABI-critical flags remain intact!
        assert!(rewritten.contains(&"debug-assertions=off".to_string()));
        assert!(rewritten.contains(&"metadata=abc123".to_string()));
        // Direct staged output replaces --out-dir + extra-filename + --emit.
        assert!(!rewritten.contains(&"--out-dir".to_string()));
        assert!(!rewritten.contains(&"extra-filename=-abc123".to_string()));
        assert!(rewritten.contains(&format!(
            "--emit=dep-info={},link={}",
            dep_d.display(),
            staged_tmp.display()
        )));
        assert!(rewritten.contains(&"--error-format=json".to_string()));
    }

    #[test]
    fn parse_dep_info_handles_escaped_spaces_and_multiple_targets() {
        let dir = std::env::temp_dir().join(format!("ok-dep-info-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let dep = dir.join("app_ui.d");
        fs::write(
            &dep,
            "target/libapp_ui.rlib: src/lib.rs src/my\\ view.rs\n\nsrc/lib.rs:\n",
        )
        .unwrap();

        let parsed = parse_dep_info_files(&dep, &dir).expect("parse dep info");
        assert!(parsed.contains(&normalize_path(&dir.join("src/lib.rs"))));
        assert!(parsed.contains(&normalize_path(&dir.join("src/my view.rs"))));
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn hot_build_plan_json_round_trip() {
        let plan = HotBuildPlan {
            signature: "0123456789abcdef".to_string(),
            cwd: PathBuf::from("/tmp/app"),
            target_cdylib_crate: Some("app_hot".to_string()),
            lockfile_stamp: Some(FileStampEntry {
                path: PathBuf::from("/tmp/app/Cargo.lock"),
                len: 4096,
                mtime_nanos: 1_700_000_000_000_000_123,
            }),
            manifest_stamps: vec![FileStampEntry {
                path: PathBuf::from("/tmp/app/hot/Cargo.toml"),
                len: 256,
                mtime_nanos: 1_700_000_000_000_000_456,
            }],
            steps: vec![CrateCompileStep {
                crate_name: "app_hot".to_string(),
                manifest_path: PathBuf::from("/tmp/app/hot/Cargo.toml"),
                manifest_dir: PathBuf::from("/tmp/app/hot"),
                src_path: PathBuf::from("/tmp/app/hot/src/lib.rs"),
                is_cdylib: true,
                program: PathBuf::from("rustc"),
                args: vec!["--crate-name".to_string(), "app_hot".to_string()],
                env: vec![("CARGO_PKG_NAME".to_string(), "app-hot".to_string())],
                dep_info_path: Some(PathBuf::from("/tmp/app/target/app_hot.d")),
                output_filenames: vec![PathBuf::from("/tmp/app/target/libapp_hot.so")],
                externs: vec![(
                    "app_ui".to_string(),
                    PathBuf::from("/tmp/app/target/libapp_ui.rlib"),
                )],
            }],
        };

        let json = plan.to_json();
        let decoded = HotBuildPlan::from_json(&json).expect("decode plan json");
        assert_eq!(decoded, plan);
    }
}
