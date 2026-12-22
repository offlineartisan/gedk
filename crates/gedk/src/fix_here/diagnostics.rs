//! Cargo JSON diagnostic parser and scope-aware build error attribution.
//!
//! Replaces brittle plain-text `error[` scraping with structured parsing of Cargo's
//! `--message-format=json` output. Each compiler error is attributed to either
//! the Fix Right Here target checkout (`target_dir`) or an external dependency (for example, a
//! concurrently edited `gedk` checkout during an `App`-scoped hot reload), so external
//! breakage is never misattributed to the agent's edits.

use std::fs;
use std::path::{Component, Path, PathBuf};

use super::json::{JsonVal, parse_json};

/// Maximum number of Unicode scalar values kept in [`ParsedBuildDiagnostics::summary`].
const MAX_SUMMARY_CHARS: usize = 180;

/// Maximum upward directory steps when searching for a crate's workspace root on disk.
const MAX_WORKSPACE_SEARCH_DEPTH: usize = 6;

/// Scope attribution for a failed Cargo build relative to `target_dir`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BuildErrorOrigin {
    /// At least one compiler error originated inside `target_dir` (the agent's own edit).
    TargetCheckout,
    /// All compiler errors with file spans or manifests originated outside `target_dir`
    /// (for example, a concurrent edit in an external `gedk` checkout).
    ExternalDependency {
        /// Root directory of the external failing crate (the parent of its `Cargo.toml`), if known.
        crate_root: Option<PathBuf>,
        /// Resolved path of a sample failing source file (or manifest) outside `target_dir`.
        sample_file: PathBuf,
    },
    /// The build failed without parseable compiler error locations (for example, a linker error,
    /// missing manifest, invalid Cargo flag, or process launch failure).
    Unknown,
}

/// Structured result of parsing a failed Cargo build's JSON and text output.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParsedBuildDiagnostics {
    /// Concise first error line (capped at 180 characters).
    pub summary: String,
    /// Human-readable compiler diagnostics extracted from JSON `message.rendered` fields, falling
    /// back to `stderr`/`stdout` when no JSON compiler error diagnostics were emitted.
    pub rendered: String,
    /// Attribution of whether the build failure belongs to `target_dir` or an external dependency.
    pub origin: BuildErrorOrigin,
    /// Deduplicated resolved file paths from primary compiler error spans, in emission order.
    pub error_files: Vec<PathBuf>,
}

/// Parses Cargo's `--message-format=json` `stdout` (and fallback `stderr`) to
/// extract rendered diagnostics, a concise summary, primary error files, and scope attribution
/// relative to `target_dir`.
pub fn parse_cargo_json_diagnostics(
    stdout: &str,
    stderr: &str,
    build_cwd: &Path,
    target_dir: &Path,
) -> ParsedBuildDiagnostics {
    let norm_target = resolve_canonical_or_lexical(target_dir);
    let norm_cwd = resolve_canonical_or_lexical(build_cwd);

    let mut rendered_errors: Vec<String> = Vec::new();
    let mut rendered_abort_fallback: Vec<String> = Vec::new();
    let mut error_files: Vec<PathBuf> = Vec::new();
    let mut has_target_error = false;
    let mut external_candidate: Option<(Option<PathBuf>, PathBuf)> = None;

    for raw_line in stdout.lines() {
        let trimmed = raw_line.trim();
        if !trimmed.starts_with('{') {
            continue;
        }
        let Ok(obj) = parse_json(trimmed) else {
            continue;
        };
        if obj.str_field("reason") != Some("compiler-message") {
            continue;
        }
        let Some(message) = obj.get("message") else {
            continue;
        };
        let Some(level) = message.str_field("level") else {
            continue;
        };
        if !is_error_level(level) {
            continue;
        }

        let msg_text = message
            .get("message")
            .and_then(JsonVal::as_str)
            .unwrap_or("")
            .trim();
        let spans = message
            .get("spans")
            .and_then(JsonVal::as_array)
            .unwrap_or(&[]);
        let rendered_piece = message
            .get("rendered")
            .and_then(JsonVal::as_str)
            .map(str::trim_end)
            .filter(|s| !s.trim().is_empty());

        // Ignore rustc's trailing "aborting due to N previous errors" summary diagnostic for
        // attribution so it never obscures real spans or triggers false External/Unknown results.
        if spans.is_empty() && is_abort_summary_message(msg_text) {
            if let Some(text) = rendered_piece {
                rendered_abort_fallback.push(text.to_string());
            }
            continue;
        }

        if let Some(text) = rendered_piece {
            rendered_errors.push(text.to_string());
        }

        let manifest_path = obj
            .str_field("manifest_path")
            .map(|p| resolve_canonical_or_lexical(Path::new(p)));
        let manifest_dir = manifest_path
            .as_deref()
            .and_then(Path::parent)
            .map(Path::to_path_buf);
        let manifest_in_target = manifest_path
            .as_deref()
            .is_some_and(|mp| mp.starts_with(&norm_target));

        let selected_spans = select_relevant_spans(spans);

        if selected_spans.is_empty() {
            // Crate-level error without file spans (e.g. missing `main`): attribute via manifest.
            if let Some(ref mp) = manifest_path {
                if manifest_in_target {
                    has_target_error = true;
                } else if external_candidate.is_none() {
                    external_candidate = Some((manifest_dir.clone(), mp.clone()));
                }
            }
            continue;
        }

        for file_name in selected_spans {
            let resolved = resolve_span_path(
                file_name,
                manifest_dir.as_deref(),
                manifest_in_target,
                &norm_cwd,
                &norm_target,
            );
            push_unique_path(&mut error_files, resolved.clone());

            let span_in_target = resolved.starts_with(&norm_target);
            if span_in_target {
                has_target_error = true;
            } else if external_candidate.is_none() {
                let crate_root = if manifest_path.is_some() && !manifest_in_target {
                    manifest_dir.clone()
                } else {
                    None
                };
                external_candidate = Some((crate_root, resolved));
            }
        }
    }

    let origin = if has_target_error {
        BuildErrorOrigin::TargetCheckout
    } else if let Some((crate_root, sample_file)) = external_candidate {
        BuildErrorOrigin::ExternalDependency {
            crate_root,
            sample_file,
        }
    } else {
        BuildErrorOrigin::Unknown
    };

    let rendered = if !rendered_errors.is_empty() {
        rendered_errors.join("\n")
    } else if !rendered_abort_fallback.is_empty() {
        rendered_abort_fallback.join("\n")
    } else {
        fallback_rendered_text(stdout, stderr)
    };

    let summary = extract_summary(&rendered, stderr, stdout);

    ParsedBuildDiagnostics {
        summary,
        rendered,
        origin,
        error_files,
    }
}

/// Parses direct `rustc --error-format=json` `stderr` output using the same span resolution and
/// scope attribution rules as [`parse_cargo_json_diagnostics`].
///
/// Returns `(parsed, has_structured_compiler_error)` so callers can distinguish genuine Rust
/// compile errors (return immediately) from environment/linker/stale-artifact failures (fall back
/// to Cargo).
pub(crate) fn parse_rustc_json_diagnostics(
    stderr: &str,
    manifest_path: Option<&Path>,
    build_cwd: &Path,
    target_dir: &Path,
) -> (ParsedBuildDiagnostics, bool) {
    let norm_target = resolve_canonical_or_lexical(target_dir);
    let norm_cwd = resolve_canonical_or_lexical(build_cwd);
    let norm_manifest = manifest_path.map(resolve_canonical_or_lexical);
    let manifest_dir = norm_manifest
        .as_deref()
        .and_then(Path::parent)
        .map(Path::to_path_buf);
    let manifest_in_target = norm_manifest
        .as_deref()
        .is_some_and(|mp| mp.starts_with(&norm_target));

    let mut rendered_errors: Vec<String> = Vec::new();
    let mut rendered_abort_fallback: Vec<String> = Vec::new();
    let mut error_files: Vec<PathBuf> = Vec::new();
    let mut has_target_error = false;
    let mut external_candidate: Option<(Option<PathBuf>, PathBuf)> = None;
    let mut has_structured_compiler_error = false;

    for raw_line in stderr.lines() {
        let trimmed = raw_line.trim();
        if !trimmed.starts_with('{') {
            continue;
        }
        let Ok(message) = parse_json(trimmed) else {
            continue;
        };
        let Some(level) = message.str_field("level") else {
            continue;
        };
        if !is_error_level(level) {
            continue;
        }

        let msg_text = message
            .get("message")
            .and_then(JsonVal::as_str)
            .unwrap_or("")
            .trim();
        let spans = message
            .get("spans")
            .and_then(JsonVal::as_array)
            .unwrap_or(&[]);
        let rendered_piece = message
            .get("rendered")
            .and_then(JsonVal::as_str)
            .map(str::trim_end)
            .filter(|s| !s.trim().is_empty());

        if spans.is_empty() && is_abort_summary_message(msg_text) {
            if let Some(text) = rendered_piece {
                rendered_abort_fallback.push(text.to_string());
            }
            continue;
        }

        // Only treat genuine source-level compiler errors as terminal; linker errors or stale
        // extern/crate-metadata errors (`E0460`/`E0463`/`E0464`/`E0514`/`E0786`) trigger a
        // transparent Cargo fallback so the cached plan self-heals.
        let error_code = message
            .get("code")
            .and_then(|c| c.str_field("code"))
            .filter(|c| !c.is_empty());
        let is_stale_extern_code = matches!(
            error_code,
            Some("E0460" | "E0463" | "E0464" | "E0514" | "E0786")
        );
        let selected_spans = select_relevant_spans(spans);
        if !is_stale_extern_code && (!selected_spans.is_empty() || error_code.is_some()) {
            has_structured_compiler_error = true;
        }

        if let Some(text) = rendered_piece {
            rendered_errors.push(text.to_string());
        }

        if selected_spans.is_empty() {
            if let Some(ref mp) = norm_manifest {
                if manifest_in_target {
                    has_target_error = true;
                } else if external_candidate.is_none() {
                    external_candidate = Some((manifest_dir.clone(), mp.clone()));
                }
            }
            continue;
        }

        for file_name in selected_spans {
            let resolved = resolve_span_path(
                file_name,
                manifest_dir.as_deref(),
                manifest_in_target,
                &norm_cwd,
                &norm_target,
            );
            push_unique_path(&mut error_files, resolved.clone());

            let span_in_target = resolved.starts_with(&norm_target);
            if span_in_target {
                has_target_error = true;
            } else if external_candidate.is_none() {
                let crate_root = if norm_manifest.is_some() && !manifest_in_target {
                    manifest_dir.clone()
                } else {
                    None
                };
                external_candidate = Some((crate_root, resolved));
            }
        }
    }

    let origin = if has_target_error {
        BuildErrorOrigin::TargetCheckout
    } else if let Some((crate_root, sample_file)) = external_candidate {
        BuildErrorOrigin::ExternalDependency {
            crate_root,
            sample_file,
        }
    } else {
        BuildErrorOrigin::Unknown
    };

    let rendered = if !rendered_errors.is_empty() {
        rendered_errors.join("\n")
    } else if !rendered_abort_fallback.is_empty() {
        rendered_abort_fallback.join("\n")
    } else {
        fallback_rendered_text("", stderr)
    };

    let summary = extract_summary(&rendered, stderr, "");

    (
        ParsedBuildDiagnostics {
            summary,
            rendered,
            origin,
            error_files,
        },
        has_structured_compiler_error,
    )
}

fn is_error_level(level: &str) -> bool {
    level == "error" || level.starts_with("error:")
}

fn is_abort_summary_message(msg_text: &str) -> bool {
    let lower = msg_text.to_ascii_lowercase();
    lower.starts_with("aborting due to ")
        || lower.starts_with("some errors have detailed explanations")
        || lower.starts_with("for more information about an error")
}

/// Returns primary span `file_name`s when any primary span exists, otherwise all non-empty span
/// `file_name`s.
fn select_relevant_spans(spans: &[JsonVal]) -> Vec<&str> {
    let mut primary = Vec::new();
    let mut all = Vec::new();

    for span in spans {
        let Some(file_name) = span.str_field("file_name") else {
            continue;
        };
        all.push(file_name);
        if span.get("is_primary").and_then(JsonVal::as_bool) == Some(true) {
            primary.push(file_name);
        }
    }

    if !primary.is_empty() { primary } else { all }
}

fn push_unique_path(list: &mut Vec<PathBuf>, path: PathBuf) {
    if !list.contains(&path) {
        list.push(path);
    }
}

/// Resolves a span's `file_name` into a normalized path.
///
/// Cargo reports relative `file_name`s relative to the workspace root of the crate being compiled
/// (or the crate's manifest directory for standalone crates). Checking `manifest_dir` and its
/// ancestors before `build_cwd` prevents an external dependency's relative `src/lib.rs` from
/// falsely matching an identically named file inside `build_cwd`.
fn resolve_span_path(
    file_name: &str,
    manifest_dir: Option<&Path>,
    manifest_in_target: bool,
    norm_cwd: &Path,
    norm_target: &Path,
) -> PathBuf {
    let raw = Path::new(file_name);
    if raw.is_absolute() {
        return resolve_canonical_or_lexical(raw);
    }

    if let Some(mdir) = manifest_dir {
        // 1. Direct child of the failing crate's manifest directory (e.g. `src/lib.rs`).
        let direct = mdir.join(raw);
        if direct.exists() {
            return resolve_canonical_or_lexical(&direct);
        }

        // 2. Walk upward from `manifest_dir` to find the crate's workspace root on disk
        //    (e.g. `crates/gedk/src/lib.rs` relative to workspace root).
        let mut cursor = mdir.parent();
        for _ in 0..MAX_WORKSPACE_SEARCH_DEPTH {
            let Some(ancestor) = cursor else {
                break;
            };
            // Never attribute an external crate's file by climbing into `target_dir`.
            if !manifest_in_target && ancestor.starts_with(norm_target) {
                break;
            }
            let candidate = ancestor.join(raw);
            if candidate.exists() {
                return resolve_canonical_or_lexical(&candidate);
            }
            cursor = ancestor.parent();
        }
    }

    // 3. When the manifest is inside `target_dir` (or absent), try resolving against `build_cwd`.
    if manifest_dir.is_none() || manifest_in_target {
        let from_cwd = norm_cwd.join(raw);
        if from_cwd.exists() {
            return resolve_canonical_or_lexical(&from_cwd);
        }
    }

    // 4. Lexical fallback when the file does not exist on disk (e.g. deleted file or unit test
    //    synthetic paths). Detect suffix/prefix overlap between `manifest_dir` and `file_name`
    //    (e.g. `.../crates/gedk` + `crates/gedk/src/lib.rs`).
    if let Some(mdir) = manifest_dir {
        return resolve_canonical_or_lexical(&join_with_overlap(mdir, raw));
    }

    resolve_canonical_or_lexical(&norm_cwd.join(raw))
}

/// Joins `base` with relative path `rel`, collapsing any trailing path components of `base` that
/// repeat the leading components of `rel` (common when Cargo reports workspace-relative span paths
/// like `crates/foo/src/lib.rs` alongside `manifest_dir = /ws/crates/foo`).
fn join_with_overlap(base: &Path, rel: &Path) -> PathBuf {
    let base_comps: Vec<Component<'_>> = base.components().collect();
    let rel_comps: Vec<Component<'_>> = rel
        .components()
        .filter(|c| !matches!(c, Component::CurDir))
        .collect();

    let max_overlap = base_comps.len().min(rel_comps.len());
    let mut best_overlap = 0usize;

    for overlap in (1..=max_overlap).rev() {
        let base_tail = &base_comps[base_comps.len() - overlap..];
        let rel_head = &rel_comps[..overlap];
        if base_tail == rel_head && base_tail.iter().all(|c| matches!(c, Component::Normal(_))) {
            best_overlap = overlap;
            break;
        }
    }

    let mut out = PathBuf::new();
    for comp in &base_comps[..base_comps.len() - best_overlap] {
        out.push(comp.as_os_str());
    }
    for comp in &rel_comps {
        out.push(comp.as_os_str());
    }
    out
}

/// Canonicalizes `path` when possible; if `path` does not exist on disk, canonicalizes its deepest
/// existing ancestor (so symlinked temp roots still compare equal) and lexically normalizes the
/// remaining suffix.
fn resolve_canonical_or_lexical(path: &Path) -> PathBuf {
    if let Ok(canon) = fs::canonicalize(path) {
        return canon;
    }

    let cleaned = lexical_normalize(path);
    let mut suffix_parts: Vec<&std::ffi::OsStr> = Vec::new();
    let mut cursor = cleaned.as_path();

    while let Some(parent) = cursor.parent() {
        if let Some(name) = cursor.file_name() {
            suffix_parts.push(name);
        }
        if parent.as_os_str().is_empty() {
            break;
        }
        if let Ok(mut canon_ancestor) = fs::canonicalize(parent) {
            for part in suffix_parts.into_iter().rev() {
                canon_ancestor.push(part);
            }
            return canon_ancestor;
        }
        cursor = parent;
    }

    cleaned
}

fn lexical_normalize(path: &Path) -> PathBuf {
    let mut stack: Vec<Component<'_>> = Vec::new();
    for comp in path.components() {
        match comp {
            Component::CurDir => {}
            Component::ParentDir => match stack.last() {
                Some(Component::Normal(_)) => {
                    stack.pop();
                }
                Some(Component::RootDir) | Some(Component::Prefix(_)) => {}
                _ => stack.push(comp),
            },
            other => stack.push(other),
        }
    }
    let mut out = PathBuf::new();
    for comp in stack {
        out.push(comp.as_os_str());
    }
    out
}

fn fallback_rendered_text(stdout: &str, stderr: &str) -> String {
    let stderr_trim = stderr.trim();
    if !stderr_trim.is_empty() {
        return stderr_trim.to_string();
    }
    stdout.trim().to_string()
}

fn extract_summary(rendered: &str, stderr: &str, stdout: &str) -> String {
    for source in [rendered, stderr, stdout] {
        for line in source.lines() {
            let trimmed = line.trim();
            if trimmed.starts_with("error[") || trimmed.starts_with("error:") {
                return cap_summary(trimmed);
            }
        }
    }

    for source in [stderr, rendered, stdout] {
        if let Some(last) = source
            .lines()
            .rev()
            .map(str::trim)
            .find(|line| !line.is_empty())
        {
            return cap_summary(last);
        }
    }

    "Build failed.".to_string()
}

fn cap_summary(line: &str) -> String {
    line.chars().take(MAX_SUMMARY_CHARS).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    static TEST_SEQ: AtomicUsize = AtomicUsize::new(1);

    struct TempTestDir(PathBuf);

    impl TempTestDir {
        fn new(label: &str) -> Self {
            let seq = TEST_SEQ.fetch_add(1, Ordering::Relaxed);
            let dir = std::env::temp_dir().join(format!(
                "gedk-diag-test-{label}-{}-{seq}",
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

    impl Drop for TempTestDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn json_escape(s: &str) -> String {
        let mut out = String::with_capacity(s.len());
        for ch in s.chars() {
            match ch {
                '\\' => out.push_str("\\\\"),
                '"' => out.push_str("\\\""),
                '\n' => out.push_str("\\n"),
                '\r' => out.push_str("\\r"),
                '\t' => out.push_str("\\t"),
                other => out.push(other),
            }
        }
        out
    }

    fn compiler_msg_line(
        manifest_path: &str,
        level: &str,
        msg: &str,
        rendered: &str,
        spans: &[(&str, bool)],
    ) -> String {
        let spans_json: Vec<String> = spans
            .iter()
            .map(|(file, primary)| {
                format!(
                    r#"{{"file_name":"{}","is_primary":{}}}"#,
                    json_escape(file),
                    primary
                )
            })
            .collect();
        format!(
            r#"{{"reason":"compiler-message","manifest_path":"{}","message":{{"level":"{}","message":"{}","rendered":"{}","spans":[{}]}}}}"#,
            json_escape(manifest_path),
            json_escape(level),
            json_escape(msg),
            json_escape(rendered),
            spans_json.join(",")
        )
    }

    #[test]
    fn error_in_target_dir_is_attributed_to_target_checkout() {
        let target = Path::new("/workspace/btv-app");
        let stdout = [
            compiler_msg_line(
                "/workspace/btv-app/crates/ui/Cargo.toml",
                "error",
                "cannot find value `x` in this scope",
                "error[E0425]: cannot find value `x` in this scope\n --> crates/ui/src/feed.rs:12:9",
                &[("crates/ui/src/feed.rs", true)],
            ),
            compiler_msg_line(
                "/workspace/btv-app/crates/ui/Cargo.toml",
                "error",
                "aborting due to 1 previous error",
                "error: aborting due to 1 previous error",
                &[],
            ),
        ]
        .join("\n");

        let parsed = parse_cargo_json_diagnostics(&stdout, "", target, target);
        assert_eq!(parsed.origin, BuildErrorOrigin::TargetCheckout);
        assert_eq!(
            parsed.summary,
            "error[E0425]: cannot find value `x` in this scope"
        );
        assert!(parsed.rendered.contains("crates/ui/src/feed.rs:12:9"));
        assert!(!parsed.rendered.contains("aborting due to 1 previous error"));
        assert_eq!(
            parsed.error_files,
            vec![PathBuf::from("/workspace/btv-app/crates/ui/src/feed.rs")]
        );
    }

    #[test]
    fn error_in_external_gedk_with_relative_or_absolute_span_is_external() {
        let target = Path::new("/workspace/btv-app");

        // Relative workspace-style file_name inside external gedk
        let stdout_rel = compiler_msg_line(
            "/other/godot-platform-rs/crates/gedk/Cargo.toml",
            "error",
            "expected `;`, found `}`",
            "error: expected `;`, found `}`\n --> crates/gedk/src/view.rs:40:1",
            &[("crates/gedk/src/view.rs", true)],
        );
        let parsed_rel = parse_cargo_json_diagnostics(&stdout_rel, "", target, target);
        assert_eq!(
            parsed_rel.origin,
            BuildErrorOrigin::ExternalDependency {
                crate_root: Some(PathBuf::from("/other/godot-platform-rs/crates/gedk")),
                sample_file: PathBuf::from(
                    "/other/godot-platform-rs/crates/gedk/src/view.rs"
                ),
            }
        );

        // Absolute file_name inside external gedk
        let stdout_abs = compiler_msg_line(
            "/other/godot-platform-rs/crates/gedk/Cargo.toml",
            "error",
            "mismatched types",
            "error[E0308]: mismatched types\n --> /other/godot-platform-rs/crates/gedk/src/app.rs:5:1",
            &[(
                "/other/godot-platform-rs/crates/gedk/src/app.rs",
                true,
            )],
        );
        let parsed_abs = parse_cargo_json_diagnostics(&stdout_abs, "", target, target);
        assert_eq!(
            parsed_abs.origin,
            BuildErrorOrigin::ExternalDependency {
                crate_root: Some(PathBuf::from("/other/godot-platform-rs/crates/gedk")),
                sample_file: PathBuf::from(
                    "/other/godot-platform-rs/crates/gedk/src/app.rs"
                ),
            }
        );
    }

    #[test]
    fn mixed_warnings_in_gedk_platform_and_error_in_target_is_target_checkout() {
        let target = Path::new("/workspace/btv-app");
        let stdout = [
            compiler_msg_line(
                "/other/godot-platform-rs/crates/gedk-platform/Cargo.toml",
                "warning",
                "unused variable: `foo`",
                "warning: unused variable: `foo`",
                &[("crates/gedk-platform/src/win.rs", true)],
            ),
            compiler_msg_line(
                "/workspace/btv-app/Cargo.toml",
                "error",
                "no method named `bar` found",
                "error[E0599]: no method named `bar` found",
                &[
                    ("src/main.rs", true),
                    (
                        "/other/godot-platform-rs/crates/gedk/src/element.rs",
                        false,
                    ),
                ],
            ),
        ]
        .join("\n");

        let parsed = parse_cargo_json_diagnostics(&stdout, "", target, target);
        assert_eq!(parsed.origin, BuildErrorOrigin::TargetCheckout);
        assert_eq!(
            parsed.error_files,
            vec![PathBuf::from("/workspace/btv-app/src/main.rs")]
        );
        assert!(!parsed.rendered.contains("unused variable"));
    }

    #[test]
    fn mixed_warnings_in_target_and_error_in_gedk_is_external_dependency() {
        let target = Path::new("/workspace/btv-app");
        let stdout = [
            compiler_msg_line(
                "/workspace/btv-app/Cargo.toml",
                "warning",
                "dead code",
                "warning: dead code",
                &[("src/ui.rs", true)],
            ),
            compiler_msg_line(
                "/other/godot-platform-rs/crates/gedk/Cargo.toml",
                "error",
                "unresolved import `crate::missing`",
                "error[E0432]: unresolved import `crate::missing`",
                &[("src/lib.rs", true)],
            ),
        ]
        .join("\n");

        let parsed = parse_cargo_json_diagnostics(&stdout, "", target, target);
        assert_eq!(
            parsed.origin,
            BuildErrorOrigin::ExternalDependency {
                crate_root: Some(PathBuf::from("/other/godot-platform-rs/crates/gedk")),
                sample_file: PathBuf::from(
                    "/other/godot-platform-rs/crates/gedk/src/lib.rs"
                ),
            }
        );
        assert_eq!(
            parsed.summary,
            "error[E0432]: unresolved import `crate::missing`"
        );
    }

    #[test]
    fn mixed_errors_in_both_target_and_external_attributes_to_target_checkout() {
        let target = Path::new("/workspace/btv-app");
        let stdout = [
            compiler_msg_line(
                "/other/godot-platform-rs/crates/gedk/Cargo.toml",
                "error",
                "external error",
                "error: external error",
                &[("src/lib.rs", true)],
            ),
            compiler_msg_line(
                "/workspace/btv-app/Cargo.toml",
                "error",
                "local error",
                "error: local error",
                &[("src/app.rs", true)],
            ),
        ]
        .join("\n");

        let parsed = parse_cargo_json_diagnostics(&stdout, "", target, target);
        assert_eq!(parsed.origin, BuildErrorOrigin::TargetCheckout);
        assert_eq!(parsed.error_files.len(), 2);
    }

    #[test]
    fn json_escapes_and_unicode_in_rendered_text_decode_cleanly() {
        let target = Path::new("/workspace/app");
        let stdout = r#"{"reason":"compiler-message","manifest_path":"/workspace/app/Cargo.toml","message":{"level":"error","message":"bad \"quote\"","rendered":"error[E0001]: bad \"quote\" in `caf\u00e9` \\ path\n --> src/lib.rs:1:1\n\t|\n\t1 | let s = \"\ud83d\ude80\";","spans":[{"file_name":"src/lib.rs","is_primary":true}]}}"#;

        let parsed = parse_cargo_json_diagnostics(stdout, "", target, target);
        assert_eq!(parsed.origin, BuildErrorOrigin::TargetCheckout);
        assert_eq!(
            parsed.summary,
            r#"error[E0001]: bad "quote" in `café` \ path"#
        );
        assert!(parsed.rendered.contains("let s = \"🚀\";"));
        assert!(parsed.rendered.contains('\t'));
    }

    #[test]
    fn plain_text_fallback_when_cargo_fails_before_emitting_json() {
        let target = Path::new("/workspace/app");
        let stderr = "error: manifest path `/workspace/app/Cargo.toml` does not exist\n";
        let parsed = parse_cargo_json_diagnostics("", stderr, target, target);

        assert_eq!(parsed.origin, BuildErrorOrigin::Unknown);
        assert_eq!(
            parsed.summary,
            "error: manifest path `/workspace/app/Cargo.toml` does not exist"
        );
        assert_eq!(parsed.rendered, stderr.trim());
        assert!(parsed.error_files.is_empty());

        // Linker error after JSON compiler-artifact lines should fall back to stderr, not JSON noise.
        let artifact_stdout = r#"{"reason":"compiler-artifact","package_id":"app 0.1.0"}"#;
        let linker_stderr =
            "error: linking with `cc` failed: exit status: 1\n  | note: undefined reference";
        let parsed_link =
            parse_cargo_json_diagnostics(artifact_stdout, linker_stderr, target, target);
        assert_eq!(parsed_link.origin, BuildErrorOrigin::Unknown);
        assert_eq!(
            parsed_link.summary,
            "error: linking with `cc` failed: exit status: 1"
        );
        assert_eq!(parsed_link.rendered, linker_stderr);
    }

    #[test]
    fn on_disk_external_src_lib_does_not_collide_with_target_src_lib() {
        let tmp = TempTestDir::new("no-collision");
        let app = tmp.path().join("app");
        let ext = tmp.path().join("godot-platform-rs/crates/gedk");
        fs::create_dir_all(app.join("src")).unwrap();
        fs::create_dir_all(ext.join("src")).unwrap();
        fs::write(app.join("Cargo.toml"), "").unwrap();
        fs::write(app.join("src/lib.rs"), "pub fn app() {}\n").unwrap();
        fs::write(ext.join("Cargo.toml"), "").unwrap();
        fs::write(ext.join("src/lib.rs"), "broken\n").unwrap();

        let ext_manifest = ext.join("Cargo.toml");
        let stdout = compiler_msg_line(
            &ext_manifest.to_string_lossy(),
            "error",
            "expected item, found `broken`",
            "error: expected item, found `broken`\n --> src/lib.rs:1:1",
            &[("src/lib.rs", true)],
        );

        let parsed = parse_cargo_json_diagnostics(&stdout, "", &app, &app);
        let canon_ext = fs::canonicalize(&ext).unwrap();
        let canon_ext_lib = fs::canonicalize(ext.join("src/lib.rs")).unwrap();
        assert_eq!(
            parsed.origin,
            BuildErrorOrigin::ExternalDependency {
                crate_root: Some(canon_ext),
                sample_file: canon_ext_lib,
            }
        );
    }

    #[test]
    fn parse_rustc_json_diagnostics_attributes_errors_and_flags_stale_externs() {
        let tmp = TempTestDir::new("rustc-json");
        let app = tmp.path().join("app");
        fs::create_dir_all(app.join("src")).unwrap();
        fs::write(app.join("Cargo.toml"), "").unwrap();
        fs::write(app.join("src/lib.rs"), "fn broken() { nope }\n").unwrap();

        let rustc_err = r#"{"rendered":"error[E0425]: cannot find value `nope`\n --> src/lib.rs:1:15","level":"error","message":"cannot find value `nope`","code":{"code":"E0425"},"spans":[{"file_name":"src/lib.rs","is_primary":true}]}"#;
        let (parsed, is_compiler_err) =
            parse_rustc_json_diagnostics(rustc_err, Some(&app.join("Cargo.toml")), &app, &app);
        assert!(is_compiler_err);
        assert_eq!(parsed.origin, BuildErrorOrigin::TargetCheckout);
        assert!(parsed.summary.contains("E0425"));

        // Missing/stale extern metadata error (E0463) must return is_compiler_err=false so the
        // direct-rustc fast path falls back to Cargo to heal.
        let stale_extern = r#"{"rendered":"error[E0463]: can't find crate for `app_ui`","level":"error","message":"can't find crate for `app_ui`","code":{"code":"E0463"},"spans":[{"file_name":"src/lib.rs","is_primary":true}]}"#;
        let (_, is_compiler_err_stale) =
            parse_rustc_json_diagnostics(stale_extern, Some(&app.join("Cargo.toml")), &app, &app);
        assert!(!is_compiler_err_stale);
    }
}
