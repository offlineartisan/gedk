//! Parsing of `cargo build --message-format=json` stdout lines. Pure: no I/O.
//!
//! Only `error` and `warning` messages with a primary span become diagnostics; trailers such
//! as `failure-note` are skipped. A span inside a macro expansion is walked outward through
//! `expansion.span` to user code. Relative file names are rustc's, so they are joined onto the
//! workspace root, not the package directory.

use std::collections::{BTreeSet, HashSet};
use std::path::{Path, PathBuf};

use serde_json::Value;

/// The most diagnostics one build keeps.
pub const MAX_DIAGNOSTICS: usize = 500;

/// A diagnostic's severity. Only these two are kept.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Level {
    /// `error`, including `error: internal compiler error`.
    Error,
    /// `warning`.
    Warning,
}

/// One compiler diagnostic, located at its primary span.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct Diagnostic {
    /// Error or warning.
    pub level: Level,
    /// The code, such as "E0308".
    pub code: Option<String>,
    /// The one-line message, such as "mismatched types".
    pub message: String,
    /// The primary span's file, absolute.
    pub file: Option<PathBuf>,
    /// 1-based line of the primary span, 0 when there is no file.
    pub line: u32,
    /// 1-based column, counted in characters.
    pub column: u32,
    /// The primary span's label, such as "expected `u32`, found `&str`".
    pub label: Option<String>,
    /// rustc's full rendered text, without ANSI codes.
    pub rendered: String,
}

/// Coarse Rust/Cargo diagnostic category used by Workbench rails and Fix Right Here prompts.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum DiagnosticKind {
    /// Unresolved or unlinked external Cargo crate (`E0433`, `can't find crate`, etc.).
    MissingCrate,
    /// Syntax / parser error.
    Syntax,
    /// Type mismatch, missing method, or unsatisfied trait bound (`E0308`, `E0277`, `E0599`).
    Type,
    /// Ownership, move, or borrow-checker error (`E0382`, `E0502`, `E0597`).
    Borrow,
    /// Cargo manifest or build-system error.
    Cargo,
    /// Anything else.
    Other,
}

impl Diagnostic {
    /// Classifies this diagnostic into a coarse [`DiagnosticKind`].
    pub fn classify(&self) -> DiagnosticKind {
        let code = self.code.as_deref().unwrap_or("");
        let msg = self.message.to_ascii_lowercase();
        let rendered = self.rendered.to_ascii_lowercase();
        if code == "E0433"
            || msg.contains("unlinked crate")
            || msg.contains("unresolved crate")
            || msg.contains("can't find crate")
            || msg.contains("no external crate")
            || rendered.contains("unlinked crate")
        {
            return DiagnosticKind::MissingCrate;
        }
        if msg.contains("expected one of")
            || msg.contains("unexpected token")
            || msg.contains("unclosed delimiter")
            || msg.contains("syntax")
        {
            return DiagnosticKind::Syntax;
        }
        if matches!(code, "E0308" | "E0277" | "E0599")
            || msg.contains("mismatched types")
            || msg.contains("trait bound")
            || msg.contains("no method named")
        {
            return DiagnosticKind::Type;
        }
        if matches!(code, "E0382" | "E0502" | "E0597")
            || msg.contains("borrow of moved value")
            || msg.contains("cannot borrow")
            || msg.contains("does not live long enough")
        {
            return DiagnosticKind::Borrow;
        }
        if msg.contains("cargo") || msg.contains("manifest") || msg.contains("rustc") {
            return DiagnosticKind::Cargo;
        }
        DiagnosticKind::Other
    }

    /// Returns "file:line:col", or the message when there is no file.
    pub fn location(&self) -> String {
        match &self.file {
            Some(f) => format!("{}:{}:{}", f.display(), self.line, self.column),
            None => self.message.clone(),
        }
    }

    /// Returns the heading the agent sees, such as "error[E0308]: mismatched types".
    pub fn heading(&self) -> String {
        let level = match self.level {
            Level::Error => "error",
            Level::Warning => "warning",
        };
        match &self.code {
            Some(code) => format!("{level}[{code}]: {}", self.message),
            None => format!("{level}: {}", self.message),
        }
    }
}

/// One meaningful line of cargo output.
#[derive(Clone, Debug, PartialEq)]
pub enum CargoLine {
    /// A kept compiler diagnostic.
    Diagnostic(Diagnostic),
    /// The module's cdylib: the artifact whose `target.name == lib_name`, whose `crate_types`
    /// include `cdylib`, and whose filename ends in `.so` or `.dylib`.
    Artifact { path: PathBuf, fresh: bool },
    /// Any other `compiler-artifact` except build scripts, by package name, for "Compiling
    /// gedk…".
    Unit(String),
    /// `build-finished`.
    Finished { success: bool },
}

/// Parses one stdout line. Returns `None` for non-JSON lines, unknown reasons, skipped
/// diagnostics, and anything malformed; it never panics.
pub fn parse_line(line: &str, ws_root: &Path, lib_name: &str) -> Option<CargoLine> {
    let line = line.trim();
    if !line.starts_with('{') {
        return None;
    }
    let v: Value = serde_json::from_str(line).ok()?;
    match v.get("reason")?.as_str()? {
        "compiler-message" => parse_message(v.get("message")?, ws_root).map(CargoLine::Diagnostic),
        "compiler-artifact" => parse_artifact(&v, lib_name),
        "build-finished" => Some(CargoLine::Finished {
            success: v.get("success")?.as_bool()?,
        }),
        _ => None,
    }
}

/// Appends `d` unless an equal diagnostic is already present or the list holds
/// [`MAX_DIAGNOSTICS`]. Returns whether it was added.
pub fn push_unique(list: &mut Vec<Diagnostic>, d: Diagnostic) -> bool {
    if list.len() >= MAX_DIAGNOSTICS || list.contains(&d) {
        return false;
    }
    list.push(d);
    true
}

const BUILTIN_CRATES: [&str; 12] = [
    "std",
    "core",
    "alloc",
    "proc_macro",
    "test",
    "crate",
    "self",
    "super",
    "gedk",
    "gedk",
    "gedk-platform",
    "gedk_platform",
];

fn is_builtin_crate(name: &str) -> bool {
    BUILTIN_CRATES.contains(&name)
}

fn extract_quoted_ident(text: &str) -> Option<&str> {
    let bytes = text.as_bytes();
    let quote_pos = bytes
        .iter()
        .position(|&b| b == b'`' || b == b'\'' || b == b'"')?;
    let quote = bytes[quote_pos];
    let rest = &text[quote_pos + 1..];
    let end = rest.as_bytes().iter().position(|&b| b == quote)?;
    let ident = &rest[..end];
    if !ident.is_empty()
        && ident
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
    {
        Some(ident)
    } else {
        None
    }
}

/// Extracts deduplicated external Cargo crate names referenced in rustc "unresolved/unlinked
/// crate" diagnostics, normalizing `_` to `-` and excluding Rust stdlib and `gedk`.
pub fn extract_missing_crates(diagnostics: &[Diagnostic]) -> Vec<String> {
    const PATTERNS: [&str; 4] = [
        "unresolved crate",
        "unlinked crate",
        "can't find crate for",
        "no external crate",
    ];
    let mut found = BTreeSet::new();
    for diag in diagnostics {
        if diag.level != Level::Error {
            continue;
        }
        for hay in [diag.message.as_str(), diag.rendered.as_str()] {
            let lower = hay.to_ascii_lowercase();
            for pat in PATTERNS {
                let mut offset = 0;
                while let Some(rel) = lower[offset..].find(pat) {
                    let after = offset + rel + pat.len();
                    if let Some(ident) = extract_quoted_ident(&hay[after..]) {
                        let normalized = ident.replace('_', "-");
                        if !is_builtin_crate(ident) && !is_builtin_crate(&normalized) {
                            found.insert(normalized);
                        }
                    }
                    offset = after;
                }
            }
        }
    }
    found.into_iter().collect()
}

/// Scans Rust source text for external crate names in `use` and `extern crate` statements,
/// excluding stdlib, `gedk`, and `local_modules`.
pub fn extract_external_rust_crates(source: &str, local_modules: &HashSet<String>) -> Vec<String> {
    let mut found = BTreeSet::new();
    for raw_line in source.lines() {
        let mut line = raw_line.trim();
        if line.starts_with("//") || line.is_empty() {
            continue;
        }
        if let Some(rest) = line.strip_prefix("pub") {
            let rest = rest.trim_start();
            let rest = if rest.starts_with('(') {
                rest.find(')').map_or(rest, |i| &rest[i + 1..]).trim_start()
            } else {
                rest
            };
            line = rest;
        }
        let root = if let Some(rest) = line.strip_prefix("use ") {
            let rest = rest.trim_start().trim_start_matches("::");
            rest.split(|c: char| !c.is_ascii_alphanumeric() && c != '_')
                .next()
        } else if let Some(rest) = line.strip_prefix("extern crate ") {
            rest.trim_start()
                .split(|c: char| !c.is_ascii_alphanumeric() && c != '_')
                .next()
        } else {
            None
        };
        if let Some(ident) = root.filter(|s| !s.is_empty()) {
            let normalized = ident.replace('_', "-");
            if !is_builtin_crate(ident)
                && !is_builtin_crate(&normalized)
                && !local_modules.contains(ident)
                && !local_modules.contains(&normalized)
            {
                found.insert(normalized);
            }
        }
    }
    found.into_iter().collect()
}

fn parse_message(m: &Value, ws_root: &Path) -> Option<Diagnostic> {
    let level = match m.get("level")?.as_str()? {
        "warning" => Level::Warning,
        // rustc reports a compiler crash as "error: internal compiler error".
        l if l == "error" || l.starts_with("error:") => Level::Error,
        _ => return None,
    };
    let spans = m.get("spans")?.as_array()?;
    let primary = spans
        .iter()
        .find(|s| s.get("is_primary").and_then(Value::as_bool) == Some(true))?;
    let span = user_span(primary, ws_root);
    let file = span
        .get("file_name")
        .and_then(Value::as_str)
        .filter(|f| !f.is_empty() && !f.starts_with('<'))
        .map(|f| resolve(f, ws_root));
    let (line, column) = if file.is_some() {
        (num(span, "line_start"), num(span, "column_start"))
    } else {
        (0, 0)
    };
    // The label belongs to the primary span, even when the location moved to the macro call.
    let label = primary
        .get("label")
        .and_then(Value::as_str)
        .filter(|l| !l.is_empty())
        .map(str::to_owned);
    Some(Diagnostic {
        level,
        code: m
            .get("code")
            .and_then(|c| c.get("code"))
            .and_then(Value::as_str)
            .map(str::to_owned),
        message: m.get("message")?.as_str()?.to_owned(),
        file,
        line,
        column,
        label,
        rendered: m
            .get("rendered")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .trim_end()
            .to_owned(),
    })
}

/// The deepest macro nesting walked; rustc never nests anywhere near this.
const MAX_EXPANSION_DEPTH: usize = 64;

/// Walks a span's `expansion.span` chain outward and returns the first span in the workspace.
/// Without one it returns the outermost span with a real file, so an error inside a std macro
/// called from gedk lands on that call rather than in `/rustc/…`; failing that, `span`.
fn user_span<'a>(span: &'a Value, ws_root: &Path) -> &'a Value {
    let mut best = span;
    let mut cur = span;
    for _ in 0..MAX_EXPANSION_DEPTH {
        let file = cur.get("file_name").and_then(Value::as_str).unwrap_or("");
        if in_workspace(file, ws_root) {
            return cur;
        }
        if is_real_file(file) {
            best = cur;
        }
        match cur.get("expansion").and_then(|e| e.get("span")) {
            Some(next) if next.is_object() => cur = next,
            _ => break,
        }
    }
    best
}

fn in_workspace(file: &str, ws_root: &Path) -> bool {
    if file.is_empty() || file.starts_with('<') {
        return false;
    }
    let p = Path::new(file);
    p.is_relative() || p.starts_with(ws_root)
}

fn is_real_file(file: &str) -> bool {
    !file.is_empty()
        && !file.starts_with('<')
        && !file.starts_with("/rustc/")
        && !file.contains("/rustlib/src/")
}

fn resolve(file: &str, ws_root: &Path) -> PathBuf {
    let p = Path::new(file);
    if p.is_absolute() {
        p.to_path_buf()
    } else {
        ws_root.join(p)
    }
}

fn num(v: &Value, key: &str) -> u32 {
    v.get(key)
        .and_then(Value::as_u64)
        .map_or(0, |n| u32::try_from(n).unwrap_or(u32::MAX))
}

fn parse_artifact(v: &Value, lib_name: &str) -> Option<CargoLine> {
    let target = v.get("target")?;
    let name = target.get("name")?.as_str()?;
    let has = |key: &str, want: &str| {
        target
            .get(key)
            .and_then(Value::as_array)
            .is_some_and(|a| a.iter().any(|k| k.as_str() == Some(want)))
    };
    if name == lib_name && has("crate_types", "cdylib") {
        let path = v
            .get("filenames")?
            .as_array()?
            .iter()
            .filter_map(Value::as_str)
            .find(|f| f.ends_with(".so") || f.ends_with(".dylib"))?;
        return Some(CargoLine::Artifact {
            path: PathBuf::from(path),
            fresh: v.get("fresh").and_then(Value::as_bool).unwrap_or(false),
        });
    }
    // A build script's unit is followed by its package's lib unit, which names it anyway.
    if has("kind", "custom-build") {
        return None;
    }
    let package = v
        .get("package_id")
        .and_then(Value::as_str)
        .and_then(package_name)
        .unwrap_or(name);
    Some(CargoLine::Unit(package.to_owned()))
}

/// Returns the package name in a package id spec: `…#name@1.0`, or `…/name#1.0` when the name
/// equals the directory's.
fn package_name(id: &str) -> Option<&str> {
    let (url, fragment) = id.rsplit_once('#')?;
    match fragment.split_once('@') {
        Some((name, _)) if !name.is_empty() => Some(name),
        _ => url.rsplit('/').next().filter(|n| !n.is_empty()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // Recorded from cargo 1.100.1 on a two-crate scratch workspace at /work/probe.
    const ERRORS: &str = include_str!("../../tests/fixtures/workbench/cargo-errors.jsonl");
    const EXPANSION: &str = include_str!("../../tests/fixtures/workbench/cargo-expansion.jsonl");
    const SUCCESS: &str = include_str!("../../tests/fixtures/workbench/cargo-success.jsonl");
    const FRESH: &str = include_str!("../../tests/fixtures/workbench/cargo-fresh.jsonl");
    const WS: &str = "/work/probe";
    const LIB: &str = "probe_mod";

    fn parse_all(text: &str) -> Vec<CargoLine> {
        text.lines()
            .filter_map(|l| parse_line(l, Path::new(WS), LIB))
            .collect()
    }

    fn diags(lines: &[CargoLine]) -> Vec<&Diagnostic> {
        lines
            .iter()
            .filter_map(|l| match l {
                CargoLine::Diagnostic(d) => Some(d),
                _ => None,
            })
            .collect()
    }

    #[test]
    fn e0308_uses_the_primary_span_and_its_label() {
        let lines = parse_all(ERRORS);
        let d = diags(&lines);
        let first = d[0];
        assert_eq!(first.level, Level::Error);
        assert_eq!(first.code.as_deref(), Some("E0308"));
        assert_eq!(first.message, "mismatched types");
        assert_eq!(
            first.file.as_deref(),
            Some(Path::new("/work/probe/src/lib.rs"))
        );
        assert_eq!((first.line, first.column), (2, 34));
        assert_eq!(first.label.as_deref(), Some("expected `u32`, found `&str`"));
        assert!(first
            .rendered
            .starts_with("error[E0308]: mismatched types\n --> src/lib.rs:2:34"));
        assert!(!first.rendered.ends_with('\n'));
        assert_eq!(first.heading(), "error[E0308]: mismatched types");
        assert_eq!(first.location(), "/work/probe/src/lib.rs:2:34");
    }

    #[test]
    fn failure_notes_are_skipped_and_the_build_finish_is_read() {
        let lines = parse_all(ERRORS);
        let d = diags(&lines);
        // Two E0308 errors and one warning; the failure-note trailer is dropped.
        assert_eq!(d.len(), 3);
        assert_eq!(d.iter().filter(|d| d.level == Level::Error).count(), 2);
        assert_eq!(d[2].level, Level::Warning);
        assert_eq!(d[2].message, "unused variable: `unused`");
        // Lints carry their name as the code.
        assert_eq!(d[2].code.as_deref(), Some("unused_variables"));
        assert_eq!(lines.last(), Some(&CargoLine::Finished { success: false }));
        assert_eq!(lines[0], CargoLine::Unit("probe-dep".into()));
        assert!(!lines
            .iter()
            .any(|l| matches!(l, CargoLine::Artifact { .. })));
    }

    #[test]
    fn a_workspace_macro_keeps_its_own_span() {
        // The macro is defined in the crate itself, so the span inside it is user code.
        let lines = parse_all(ERRORS);
        let d = diags(&lines);
        assert_eq!((d[1].line, d[1].column), (1, 42));
        assert_eq!(
            d[1].file.as_deref(),
            Some(Path::new("/work/probe/src/lib.rs"))
        );
    }

    #[test]
    fn a_std_macro_span_walks_out_to_the_call() {
        let lines = parse_all(EXPANSION);
        let d = diags(&lines);
        let eq = d
            .iter()
            .find(|d| d.message.starts_with("binary operation `==`"))
            .expect("E0369 present");
        assert_eq!(eq.code.as_deref(), Some("E0369"));
        assert_eq!(
            eq.file.as_deref(),
            Some(Path::new("/work/probe/src/lib.rs"))
        );
        assert_eq!(eq.line, 2);
        for d in &d {
            let file = d.file.as_ref().expect("every kept diagnostic has a file");
            assert!(file.starts_with(WS), "{file:?} left the workspace");
        }
        // The derive's primary span is in user code already, with an expansion attached.
        let copy = d
            .iter()
            .find(|d| d.code.as_deref() == Some("E0204"))
            .expect("E0204 present");
        assert_eq!((copy.line, copy.column), (4, 35));
    }

    #[test]
    fn an_external_macro_with_no_workspace_call_stays_on_the_outermost_real_file() {
        let line = r#"{"reason":"compiler-message","message":{"level":"error","message":"m","rendered":"r","spans":[{"is_primary":true,"file_name":"/rustc/abc/library/core/src/macros/mod.rs","line_start":47,"column_start":3,"expansion":{"span":{"file_name":"/src/gedk/src/a.rs","line_start":9,"column_start":5,"expansion":null}}}]}}"#;
        match parse_line(line, Path::new(WS), LIB) {
            Some(CargoLine::Diagnostic(d)) => {
                assert_eq!(d.file.as_deref(), Some(Path::new("/src/gedk/src/a.rs")));
                assert_eq!((d.line, d.column), (9, 5));
            }
            other => panic!("unexpected {other:?}"),
        }
    }

    #[test]
    fn success_yields_the_cdylib_artifact() {
        let lines = parse_all(SUCCESS);
        assert!(lines.contains(&CargoLine::Artifact {
            path: PathBuf::from("/work/tgt/debug/libprobe_mod.so"),
            fresh: false,
        }));
        assert_eq!(lines.last(), Some(&CargoLine::Finished { success: true }));
        assert_eq!(diags(&lines).len(), 1);
    }

    #[test]
    fn macos_cdylib_is_selected_over_the_rlib() {
        let lines = parse_all(&SUCCESS.replace("libprobe_mod.so", "libprobe_mod.dylib"));
        assert!(lines.contains(&CargoLine::Artifact {
            path: PathBuf::from("/work/tgt/debug/libprobe_mod.dylib"),
            fresh: false,
        }));
    }

    #[test]
    fn a_no_op_build_reports_a_fresh_artifact() {
        let lines = parse_all(FRESH);
        assert!(lines.contains(&CargoLine::Artifact {
            path: PathBuf::from("/work/tgt/debug/libprobe_mod.so"),
            fresh: true,
        }));
    }

    #[test]
    fn another_lib_name_is_only_a_unit() {
        let lines: Vec<_> = SUCCESS
            .lines()
            .filter_map(|l| parse_line(l, Path::new(WS), "other"))
            .collect();
        assert!(lines.contains(&CargoLine::Unit("probe-mod".into())));
        assert!(!lines
            .iter()
            .any(|l| matches!(l, CargoLine::Artifact { .. })));
    }

    #[test]
    fn junk_never_panics() {
        for line in [
            "",
            "   Compiling gedk v0.1.0",
            "{",
            "{}",
            r#"{"reason":5}"#,
            r#"{"reason":"compiler-message"}"#,
            r#"{"reason":"compiler-message","message":{"level":"error","spans":"x"}}"#,
            r#"{"reason":"compiler-message","message":{"level":"error","message":"m","spans":[{"is_primary":true,"line_start":-3,"expansion":{"span":7}}]}}"#,
            r#"{"reason":"compiler-artifact","target":{"name":"probe_mod","crate_types":["cdylib"]},"filenames":[1,2]}"#,
            r#"{"reason":"build-finished"}"#,
            r#"{"reason":"build-script-executed","package_id":"x"}"#,
        ] {
            let _ = parse_line(line, Path::new(WS), LIB);
        }
        // A primary span with no file keeps the diagnostic but drops the location.
        let d = parse_line(
            r#"{"reason":"compiler-message","message":{"level":"error: internal compiler error","message":"boom","rendered":"x","spans":[{"is_primary":true,"file_name":"<anon>","line_start":3}]}}"#,
            Path::new(WS),
            LIB,
        );
        match d {
            Some(CargoLine::Diagnostic(d)) => {
                assert_eq!(d.level, Level::Error);
                assert_eq!((d.file, d.line, d.column), (None, 0, 0));
            }
            other => panic!("unexpected {other:?}"),
        }
    }

    #[test]
    fn build_script_units_are_skipped() {
        let line = r#"{"reason":"compiler-artifact","package_id":"registry+https://github.com/rust-lang/crates.io-index#serde@1.0.230","target":{"kind":["custom-build"],"crate_types":["bin"],"name":"build-script-build"},"filenames":[],"fresh":false}"#;
        assert_eq!(parse_line(line, Path::new(WS), LIB), None);
    }

    #[test]
    fn package_names_come_from_both_id_forms() {
        assert_eq!(
            package_name("path+file:///src/godot-platform-rs/crates/gedk#0.1.0"),
            Some("gedk")
        );
        assert_eq!(
            package_name("registry+https://github.com/rust-lang/crates.io-index#serde@1.0.230"),
            Some("serde")
        );
        assert_eq!(package_name("no-fragment"), None);
    }

    #[test]
    fn push_unique_dedupes_and_caps() {
        let lines = parse_all(ERRORS);
        let d = diags(&lines);
        let mut list = Vec::new();
        assert!(push_unique(&mut list, d[0].clone()));
        assert!(!push_unique(&mut list, d[0].clone()));
        for i in 0..MAX_DIAGNOSTICS * 2 {
            let mut x = d[0].clone();
            x.line = i as u32 + 100;
            push_unique(&mut list, x);
        }
        assert_eq!(list.len(), MAX_DIAGNOSTICS);
    }

    #[test]
    fn classifies_diagnostics_and_extracts_missing_and_external_crates() {
        let missing = Diagnostic {
            level: Level::Error,
            code: Some("E0433".into()),
            message: "failed to resolve: use of undeclared crate or module `serde_json`".into(),
            file: Some(PathBuf::from("/work/src/app.rs")),
            line: 3,
            column: 5,
            label: None,
            rendered: "error[E0433]: unresolved crate `serde_json`\nerror: can't find crate for `chrono`\nerror: no external crate `gedk`".into(),
        };
        assert_eq!(missing.classify(), DiagnosticKind::MissingCrate);
        assert_eq!(
            extract_missing_crates(&[missing]),
            vec!["chrono".to_owned(), "serde-json".to_owned()]
        );

        let ty = Diagnostic {
            level: Level::Error,
            code: Some("E0308".into()),
            message: "mismatched types".into(),
            file: None,
            line: 0,
            column: 0,
            label: None,
            rendered: String::new(),
        };
        assert_eq!(ty.classify(), DiagnosticKind::Type);

        let borrow = Diagnostic {
            level: Level::Error,
            code: Some("E0382".into()),
            message: "borrow of moved value: `x`".into(),
            file: None,
            line: 0,
            column: 0,
            label: None,
            rendered: String::new(),
        };
        assert_eq!(borrow.classify(), DiagnosticKind::Borrow);

        let mut locals = HashSet::new();
        locals.insert("node_bus".to_owned());
        let src = r#"
            use std::collections::HashMap;
            use gedk::prelude::*;
            use crate::app::AppView;
            use node_bus::NodeBusClient;
            pub use serde_json::Value;
            extern crate rand;
        "#;
        assert_eq!(
            extract_external_rust_crates(src, &locals),
            vec!["rand".to_owned(), "serde-json".to_owned()]
        );
    }
}
