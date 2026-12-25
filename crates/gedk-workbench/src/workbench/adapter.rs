//! Generated adapter crates for Adapter targets: apps that name a root view instead of
//! exporting `gedk_module`.
//!
//! An adapter lives in `<adapters_dir>/<path_hash(workspace_root)>/<pkg>/` and holds an empty
//! `[workspace]`, a dependency on the user crate, a dependency on gedk, a `Cargo.lock`
//! copied from the project, and a `Shell: HostView` that boxes the root entity. The module
//! name is the package name and state carry is opt-in via a sandbox workbench_state module.
//!
//! The gedk dependency names the same package the user crate resolves, or cargo
//! builds two gedks and the root's `Context` does not match the shell's. Cargo treats
//! a path, a git URL with a branch, and the same URL with a rev as different packages, so the
//! project's `Cargo.lock` says which source the user crate got: a path package is named by
//! its directory, a git one by the same URL and branch, tag or rev (the copied lockfile pins
//! the commit), and a crates.io one by its exact version.
//!
//! A declared view names its `HostView` type instead of a root function, so its adapter exports
//! that type directly and keeps its saved state, parameters and edits. Every view of an app gets
//! an adapter of its own, `<pkg>/<view>/`, and they share the project's target directory.
//!
//! Cargo reads `[patch]` only from the workspace root, and the adapter is a workspace of its
//! own, so the project's `[patch.*]` tables are copied in with relative paths made absolute.
//! Without them a user crate that depends on a git gedk patched to a local copy would
//! get the git one in the adapter, beside the local one the adapter names.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use super::build::path_hash;
use super::project::{Discovery, Target, Tier, CRATES_IO};

/// Writes (or rewrites, only when the content changed) the adapter for `t` under
/// `adapters_dir` and returns a Module-tier target for it: the adapter's manifest, package
/// name `<pkg>-workbench-adapter`, and its lib name. A target that is not an Adapter is an
/// `InvalidInput` error.
pub fn write_adapter(d: &Discovery, t: &Target, adapters_dir: &Path) -> io::Result<Target> {
    let (root, pass_app_mut) = match &t.tier {
        Tier::Adapter { root } => (root.as_str(), false),
        Tier::Sandbox { root } => (root.as_str(), true),
        Tier::View { panel } => (panel.as_str(), false),
        Tier::Module => {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                format!("{} is not an adapter target", t.package),
            ));
        }
    };
    if !is_rust_path(root) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!(
                "workbench root {root:?} is not a Rust path such as crate::app::workbench_root"
            ),
        ));
    }
    // The adapter compiles against gedk's own types, so it takes the copy this
    // target resolves, which need not be the one the project's modules use.
    let ok_crate = t.ok_dir.as_deref().and_then(ok_crate_dir).ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::NotFound,
            format!("{} does not resolve an gedk crate", t.package),
        )
    })?;
    let user_dir = t.manifest.parent().ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::InvalidInput,
            "the target manifest has no directory",
        )
    })?;
    let project_lock = d.workspace_root.join("Cargo.lock");
    let lock_text = fs::read_to_string(&project_lock);
    let ok_dep = match &lock_text {
        Ok(lock) => match ok_dependency(lock, &t.package, &ok_crate) {
            Ok(dep) => dep,
            // Sandbox crates seeded with gedk's lockfile may not have a package
            // entry for the sandbox yet; fall back directly to the resolved local path.
            Err(_) if pass_app_mut && ok_crate.join("Cargo.toml").is_file() => {
                format!(
                    "path = {}, default-features = false",
                    toml_str(&ok_crate.to_string_lossy())
                )
            }
            Err(e) => return Err(e),
        },
        Err(_) if pass_app_mut && ok_crate.join("Cargo.toml").is_file() => {
            format!(
                "path = {}, default-features = false",
                toml_str(&ok_crate.to_string_lossy())
            )
        }
        Err(e) => {
            return Err(io::Error::new(
                e.kind(),
                format!(
                    "could not read {} to tell which gedk {} uses ({e}); build the project once with cargo, then reopen it",
                    project_lock.display(),
                    t.package
                ),
            ));
        }
    };
    // A workspace root that cannot be read has no patches cargo could have applied either.
    let patches = fs::read_to_string(d.workspace_root.join("Cargo.toml"))
        .map(|text| patch_tables(&text, &d.workspace_root))
        .unwrap_or_default();

    let mut dir = adapters_dir
        .join(path_hash(&d.workspace_root))
        .join(&t.package);
    let mut hosted = t.package.clone();
    if let Some(view) = &t.view {
        dir = dir.join(view);
        hosted = format!("{hosted}--{view}");
    }
    fs::create_dir_all(dir.join("src"))?;
    let package = adapter_package(&hosted);
    let lib_name = package.replace('-', "_");
    write_if_changed(
        &dir.join("Cargo.toml"),
        &manifest(
            &package,
            &lib_name,
            &t.package,
            &t.lib_name,
            user_dir,
            &ok_dep,
            &patches,
        ),
    )?;
    let qualified = qualified_root(root, &t.lib_name);
    // `window_options` gives the frame the size the app opens at.
    let lib = fs::read_to_string(user_dir.join("src/lib.rs")).unwrap_or_default();
    let sized = lib
        .lines()
        .any(|line| line.trim_start().starts_with("pub fn window_options("));
    let mut src = if let (Tier::View { .. }, Some(view)) = (&t.tier, &t.view) {
        view_source(&t.package, view, &qualified)
    } else if pass_app_mut {
        shell_source_inner(&t.package, &qualified, "cx.app_mut()",
            lib.lines().any(|line| line.trim_start().strip_prefix("pub mod workbench_state").is_some_and(|tail| tail.trim_start().starts_with([';','{']))))
    } else {
        shell_source(&t.package, &qualified)
    };
    if sized && !matches!(t.tier, Tier::Adapter { .. }) {
        src.push_str(&format!(
            r#"
#[unsafe(no_mangle)]
pub extern "C" fn gedk_window_size_v1() -> u64 {{
    let opts = ::{}::window_options();
    (u64::from(opts.width) << 32) | u64::from(opts.height)
}}
"#,
            t.lib_name
        ));
    }
    write_if_changed(&dir.join("src/lib.rs"), &src)?;
    if project_lock.is_file() {
        copy_lock(&project_lock, &dir.join("Cargo.lock"))?;
    }
    Ok(Target {
        package,
        manifest: dir.join("Cargo.toml"),
        lib_name,
        tier: Tier::Module,
        ok_dir: t.ok_dir.clone(),
        ok_has_host: t.ok_has_host,
        view: t.view.clone(),
    })
}

/// Returns every `[patch.*]` table in workspace manifest `text` as written, with each
/// relative `path` made absolute against `root`, where cargo resolves it. Other tables are
/// left out.
fn patch_tables(text: &str, root: &Path) -> String {
    let mut out = String::new();
    let mut in_patch = false;
    for line in text.lines() {
        let t = line.trim_start();
        if t.starts_with('[') {
            in_patch = is_patch_header(t);
        }
        if in_patch {
            out.push_str(&absolute_paths(line, root));
            out.push('\n');
        }
    }
    out
}

/// Returns whether trimmed line `t` opens `[patch]` or a `[patch.<source>]` table.
fn is_patch_header(t: &str) -> bool {
    t.strip_prefix('[')
        .filter(|r| !r.starts_with('['))
        .and_then(|r| r.trim_start().strip_prefix("patch"))
        .is_some_and(|r| r.trim_start().starts_with(['.', ']']))
}

/// Returns `line` with each `path = "<relative>"` key made absolute against `root`. Strings
/// and comments are copied as they are, so a `path` inside one is not a key.
fn absolute_paths(line: &str, root: &Path) -> String {
    let mut out = String::with_capacity(line.len());
    let mut rest = line;
    let mut prev: Option<char> = None;
    while let Some(c) = rest.chars().next() {
        if c == '#' {
            out.push_str(rest);
            break;
        }
        if c == '"' || c == '\'' {
            let n = quoted_len(rest);
            out.push_str(&rest[..n]);
            rest = &rest[n..];
            prev = Some(c);
            continue;
        }
        let at_key = prev.is_none_or(|p| matches!(p, ' ' | '\t' | '{' | ',' | '.'));
        if let Some((len, value)) = at_key.then(|| path_entry(rest)).flatten() {
            if Path::new(&value).is_relative() {
                let abs = root.join(&value);
                out.push_str(&format!("path = {}", toml_str(&abs.to_string_lossy())));
                rest = &rest[len..];
                prev = Some('"');
                continue;
            }
        }
        out.push(c);
        rest = &rest[c.len_utf8()..];
        prev = Some(c);
    }
    out
}

/// When `s` starts with a `path = "<value>"` key and string, returns the bytes they span and
/// the value.
fn path_entry(s: &str) -> Option<(usize, String)> {
    let value = s
        .strip_prefix("path")?
        .trim_start()
        .strip_prefix('=')?
        .trim_start();
    if !value.starts_with(['"', '\'']) {
        return None;
    }
    let n = quoted_len(value);
    let literal = &value[..n];
    let decoded = match literal.strip_prefix('\'') {
        Some(inner) => inner.strip_suffix('\'')?.to_owned(),
        None => basic_string(literal)?,
    };
    Some((s.len() - value.len() + n, decoded))
}

/// Returns the length in bytes of the TOML string `s` starts with, quotes included, or all of
/// `s` when the string does not close on this line.
fn quoted_len(s: &str) -> usize {
    let mut chars = s.char_indices();
    let Some((_, quote)) = chars.next() else {
        return 0;
    };
    while let Some((i, c)) = chars.next() {
        if c == quote {
            return i + 1;
        }
        if c == '\\' && quote == '"' {
            chars.next();
        }
    }
    s.len()
}

/// Returns the adapter's `src/lib.rs` for package `package` whose root function is `root`.
/// `root` is used as written, so it must start with the user crate's name; `write_adapter`
/// turns a leading `crate::` into that name first.
pub fn shell_source(package: &str, root: &str) -> String {
    shell_source_inner(package, root, "cx", false)
}

/// Returns the adapter's `src/lib.rs` for a Workbench sandbox crate whose entry
/// function has signature `fn(&mut App) -> Entity<V>`.
pub fn sandbox_shell_source(package: &str, root: &str) -> String {
    shell_source_inner(package, root, "cx.app_mut()", false)
}

/// Returns the adapter's `src/lib.rs` for view `view` of `package`, whose `HostView` type is
/// `panel`, written with the user crate's name.
fn view_source(package: &str, view: &str, panel: &str) -> String {
    let name = c_literal(&format!("{package}/{view}"));
    format!(
        r#"//! Generated by the GEDK Workbench to host the `{view}` view of `{package}`. Rewritten on
//! every build; edit `{panel}` instead.
use gedk::host::{{Module, PanelApi}};

static PANEL: PanelApi = PanelApi::of::<{panel}>();
static MODULE: Module = Module::new(c"{name}", c"workbench view", Some(&PANEL), None);

#[unsafe(no_mangle)]
pub extern "C" fn gedk_module() -> *const Module {{
    &MODULE
}}
"#
    )
}

fn shell_source_inner(package: &str, root: &str, arg: &str, stateful: bool) -> String {
    let name = c_literal(package);
    // Resolve the external crate even when its name (e.g. canvas) is also in the GEDK prelude.
    let root = root.trim_start_matches("::");
    let user = root.split("::").next().unwrap();
    let (fields, init, hooks) = if stateful {
        ("save_root: Box<dyn Fn(&App) -> Vec<f64>>, restore_root: Box<dyn Fn(&mut App, &[f64]) -> bool>,",
         format!(r#"save_root: Box::new({{let root = root.clone(); move |app| ::{user}::workbench_state::save(root.read(app))}}),
            restore_root: Box::new({{let root = root.clone(); move |app, data| root.update(app, |v, cx| {{
                let ok = ::{user}::workbench_state::restore(v, data);
                cx.notify();
                ok
            }})}}),"#),
         format!(r#"const STATE_SCHEMA: u64 = ::{user}::workbench_state::SCHEMA;
    fn save_with_app(&self, app: &App) -> Vec<f64> {{ (self.save_root)(app) }}
    fn restore_with_app(&mut self, data: &[f64], app: &mut App) -> bool {{ (self.restore_root)(app, data) }}"#))
    } else { ("", String::new(), String::new()) };
    format!(
        r#"//! Generated by the GEDK Workbench to host `{package}` as a module. Rewritten on every
//! build; edit `{root}` instead.
use gedk::host::{{Edits, HostState, HostView, Module, PanelApi}};
use gedk::prelude::*;
use gedk::AnyElement;

/// Hosts the app's root view. The box erases the root's type, so this crate never names it.
pub struct Shell {{
    {fields}
    inner: Box<dyn Fn() -> AnyElement>,
    state: HostState,
    edits: Edits,
}}

impl HostView for Shell {{
    {hooks}
    fn new(cx: &mut Context<Self>) -> Self {{
        let root = ::{root}({arg});
        Self {{
            {init}
            inner: Box::new(move || root.clone().into_any_element()),
            state: HostState::default(),
            edits: Edits::default(),
        }}
    }}
    fn state(&mut self) -> &mut HostState {{
        &mut self.state
    }}
    fn edits(&self) -> &Edits {{
        &self.edits
    }}
    fn edits_mut(&mut self) -> &mut Edits {{
        &mut self.edits
    }}
}}

impl Render for Shell {{
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {{
        div().size_full().child((self.inner)())
    }}
}}

static PANEL: PanelApi = PanelApi::of::<Shell>();
static MODULE: Module = Module::new(c"{name}", c"workbench adapter", Some(&PANEL), None);

#[unsafe(no_mangle)]
pub extern "C" fn gedk_module() -> *const Module {{
    &MODULE
}}
"#
    )
}

/// Returns the adapter's package name for user package `pkg`.
fn adapter_package(pkg: &str) -> String {
    format!("{pkg}-workbench-adapter")
}

/// One `[[package]]` of a Cargo.lock.
#[derive(Debug, Default)]
struct LockPackage {
    name: String,
    version: String,
    /// `None` for a path package.
    source: Option<String>,
    /// `name`, `name version` or `name version (source)`.
    dependencies: Vec<String>,
}

/// Reads the `[[package]]` tables of a Cargo.lock. Cargo writes one key per line and one
/// dependency per line, which is all this reads; anything else is skipped.
fn lock_packages(text: &str) -> Vec<LockPackage> {
    let mut out = Vec::new();
    let mut current: Option<LockPackage> = None;
    let mut in_deps = false;
    for line in text.lines() {
        let t = line.trim();
        if in_deps {
            let (item, closes) = match t.strip_suffix(']') {
                Some(rest) => (rest, true),
                None => (t, false),
            };
            if let (Some(p), Some(dep)) = (current.as_mut(), basic_string(item)) {
                p.dependencies.push(dep);
            }
            in_deps = !closes;
            continue;
        }
        if t.starts_with('[') {
            out.extend(current.take());
            if t == "[[package]]" {
                current = Some(LockPackage::default());
            }
            continue;
        }
        let (Some(p), Some((key, value))) = (current.as_mut(), t.split_once('=')) else {
            continue;
        };
        let value = value.trim();
        match key.trim() {
            "name" => p.name = basic_string(value).unwrap_or_default(),
            "version" => p.version = basic_string(value).unwrap_or_default(),
            "source" => p.source = basic_string(value),
            "dependencies" => {
                let inner = value.strip_prefix('[').unwrap_or(value);
                match inner.strip_suffix(']') {
                    Some(all) => p
                        .dependencies
                        .extend(all.split(',').filter_map(basic_string)),
                    None => {
                        p.dependencies.extend(basic_string(inner));
                        in_deps = true;
                    }
                }
            }
            _ => {}
        }
    }
    out.extend(current);
    out
}

/// Returns the value of a TOML basic string such as `"a\"b",`, or `None` when `s` is not one.
fn basic_string(s: &str) -> Option<String> {
    let s = s.trim().trim_end_matches(',').trim_end();
    let inner = s.strip_prefix('"')?.strip_suffix('"')?;
    let mut out = String::with_capacity(inner.len());
    let mut chars = inner.chars();
    while let Some(c) = chars.next() {
        if c == '\\' {
            out.push(chars.next()?);
        } else {
            out.push(c);
        }
    }
    Some(out)
}

/// Returns the inside of the adapter's gedk dependency table, naming the package that
/// `package` resolves in the project's Cargo.lock `lock`. A path package is `ok_crate`, the
/// copy discovery found. The error says why no adapter can be made.
fn ok_dependency(lock: &str, package: &str, ok_crate: &Path) -> io::Result<String> {
    let unknown = || {
        io::Error::new(
            io::ErrorKind::NotFound,
            format!(
                "Cargo.lock does not say which gedk {package} uses; build the project once with cargo, then reopen it"
            ),
        )
    };
    let packages = lock_packages(lock);
    let mut chosen: Option<&LockPackage> = None;
    let wanted = packages
        .iter()
        .filter(|p| p.name == package && p.source.is_none())
        .flat_map(|p| &p.dependencies)
        .filter_map(|dep| {
            let mut parts = dep.splitn(3, ' ');
            (parts.next()? == "gedk").then(|| (parts.next(), parts.next()))
        });
    for (version, source) in wanted {
        let source = source.map(|s| s.trim_start_matches('(').trim_end_matches(')'));
        let mut matching = packages.iter().filter(|p| {
            p.name == "gedk"
                && version.is_none_or(|v| v == p.version)
                && source.is_none_or(|s| Some(s) == p.source.as_deref())
        });
        let (Some(found), None) = (matching.next(), matching.next()) else {
            return Err(unknown());
        };
        if chosen.is_some_and(|c| !std::ptr::eq(c, found)) {
            return Err(unknown());
        }
        chosen = Some(found);
    }
    let ok = chosen.ok_or_else(unknown)?;
    let spec = match ok.source.as_deref() {
        None => format!("path = {}", toml_str(&ok_crate.to_string_lossy())),
        Some(s) if CRATES_IO.contains(&s) => {
            format!("version = {}", toml_str(&format!("={}", ok.version)))
        }
        Some(s) if s.starts_with("git+") => git_spec(s).ok_or_else(unknown)?,
        Some(s) => {
            return Err(io::Error::new(
                io::ErrorKind::Unsupported,
                format!(
                    "{package} gets gedk from {s}, which a generated adapter cannot name; depend on gedk by path or git to run it here"
                ),
            ));
        }
    };
    Ok(format!("{spec}, default-features = false, features = [\"renderer\"]"))
}

/// Turns a lockfile source `git+<url>[?branch=|tag=|rev=<ref>]#<commit>` into
/// `git = "<url>"` plus the same reference, so cargo sees the user crate's own source.
fn git_spec(source: &str) -> Option<String> {
    let rest = source.strip_prefix("git+")?;
    let rest = rest.split_once('#').map_or(rest, |(r, _)| r);
    let (url, query) = rest.split_once('?').unwrap_or((rest, ""));
    if url.is_empty() {
        return None;
    }
    let mut spec = format!("git = {}", toml_str(url));
    for pair in query.split('&').filter(|p| !p.is_empty()) {
        let (key, value) = pair.split_once('=')?;
        if !matches!(key, "branch" | "tag" | "rev") {
            return None;
        }
        spec.push_str(&format!(", {key} = {}", toml_str(&percent_decode(value)?)));
    }
    Some(spec)
}

/// Decodes `%XX` escapes, as cargo writes a branch or tag with `/` or other reserved bytes.
fn percent_decode(s: &str) -> Option<String> {
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'%' => {
                let hex = std::str::from_utf8(bytes.get(i + 1..i + 3)?).ok()?;
                out.push(u8::from_str_radix(hex, 16).ok()?);
                i += 3;
            }
            b'+' => {
                out.push(b' ');
                i += 1;
            }
            b => {
                out.push(b);
                i += 1;
            }
        }
    }
    String::from_utf8(out).ok()
}

/// Returns the adapter's `Cargo.toml`. The user crate is a dependency under its lib name, so
/// `<lib>::path::root` resolves whatever the package is called. `ok_dep` is the inside of the
/// gedk dependency's table.
fn manifest(
    package: &str,
    lib_name: &str,
    user_package: &str,
    user_lib: &str,
    user_dir: &Path,
    ok_dep: &str,
    patches: &str,
) -> String {
    let mut out = format!(
        r#"# Generated by the GEDK Workbench. Rewritten on every build.
[package]
name = {package}
version = "0.0.0"
edition = "2024"
publish = false

[lib]
name = {lib_name}
path = "src/lib.rs"
crate-type = ["cdylib"]

[dependencies]
{user_lib} = {{ package = {user_package}, path = {user_dir} }}
gedk = {{ {ok_dep} }}

# An empty workspace keeps this crate out of any workspace above the cache directory.
[workspace]
"#,
        package = toml_str(package),
        lib_name = toml_str(lib_name),
        user_package = toml_str(user_package),
        user_dir = toml_str(&user_dir.to_string_lossy()),
    );
    if !patches.is_empty() {
        out.push_str("\n# The project's patches, so the user crate resolves what it does there.\n");
        out.push_str(patches);
    }
    out
}

/// Returns `s` as a TOML basic string, quoted and escaped.
pub(crate) fn toml_str(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 2);
    out.push('"');
    for c in s.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\t' => out.push_str("\\t"),
            '\r' => out.push_str("\\r"),
            c if c.is_control() => out.push_str(&format!("\\u{:04X}", c as u32)),
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

/// Returns `s` escaped for the inside of a Rust `c"…"` literal. Package names are ASCII
/// letters, digits, `-` and `_`, so this only guards against a hand-edited manifest.
fn c_literal(s: &str) -> String {
    s.chars()
        .filter(|c| *c != '\0')
        .flat_map(char::escape_default)
        .collect()
}

/// Returns whether `root` is a plain `a::b::c` path, so it can be pasted into source.
fn is_rust_path(root: &str) -> bool {
    !root.is_empty()
        && root.split("::").all(|seg| {
            let mut chars = seg.chars();
            chars
                .next()
                .is_some_and(|c| c.is_ascii_alphabetic() || c == '_')
                && chars.all(|c| c.is_ascii_alphanumeric() || c == '_')
        })
}

/// Turns a leading `crate::` into the user crate's lib name, since in the adapter `crate` is
/// the adapter itself. A bare function name is taken to live at the user crate's root.
fn qualified_root(root: &str, user_lib: &str) -> String {
    if let Some(rest) = root.strip_prefix("crate::") {
        format!("{user_lib}::{rest}")
    } else if root.contains("::") {
        root.to_owned()
    } else {
        format!("{user_lib}::{root}")
    }
}

/// Returns the gedk crate directory inside checkout `ok_dir`: `crates/gedk`
/// when it has one, else `ok_dir` itself when that is the crate.
fn ok_crate_dir(ok_dir: &Path) -> Option<PathBuf> {
    let nested = ok_dir.join("crates").join("gedk");
    if nested.join("Cargo.toml").is_file() {
        Some(nested)
    } else if ok_dir.join("Cargo.toml").is_file() {
        Some(ok_dir.to_path_buf())
    } else {
        None
    }
}

fn write_if_changed(path: &Path, content: &str) -> io::Result<()> {
    if fs::read(path).is_ok_and(|old| old == content.as_bytes()) {
        return Ok(());
    }
    let tmp = path.with_extension("tmp");
    fs::write(&tmp, content)?;
    fs::rename(&tmp, path)
}

/// Copies the project's lockfile when the adapter has none or the project's changed since,
/// so the adapter builds the same dependency versions. Cargo then adds the adapter's own
/// entry, which makes the copy newer until the project's lockfile changes again.
fn copy_lock(project_lock: &Path, adapter_lock: &Path) -> io::Result<()> {
    let Ok(src) = fs::metadata(project_lock) else {
        return Ok(());
    };
    let stale = match fs::metadata(adapter_lock) {
        Ok(dst) => match (src.modified(), dst.modified()) {
            (Ok(s), Ok(d)) => s > d,
            _ => true,
        },
        Err(_) => true,
    };
    if stale {
        let tmp = adapter_lock.with_extension("lock.tmp");
        fs::copy(project_lock, &tmp)?;
        fs::rename(&tmp, adapter_lock)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp(label: &str) -> PathBuf {
        let dir =
            std::env::temp_dir().join(format!("btv-wb-adapter-{label}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).expect("temp dir");
        dir
    }

    /// A project lockfile where df-sim-studio uses a path gedk.
    const PATH_LOCK: &str = r#"# This file is automatically @generated by Cargo.
version = 4

[[package]]
name = "df-sim-studio"
version = "0.1.0"
dependencies = [
 "gedk",
]

[[package]]
name = "gedk"
version = "0.1.0"
"#;

    fn fixture(dir: &Path) -> (Discovery, Target) {
        let ok = dir.join("kit/crates/gedk");
        fs::create_dir_all(&ok).expect("ok");
        fs::write(ok.join("Cargo.toml"), "[package]").expect("ok manifest");
        let ws = dir.join("ws");
        fs::create_dir_all(ws.join("studio")).expect("ws");
        fs::write(ws.join("Cargo.lock"), PATH_LOCK).expect("lock");
        let target = Target {
            package: "df-sim-studio".into(),
            manifest: ws.join("studio/Cargo.toml"),
            lib_name: "df_sim_studio".into(),
            tier: Tier::Adapter {
                root: "crate::app::workbench_root".into(),
            },
            ok_dir: Some(dir.join("kit")),
            ok_has_host: true,
            view: None,
        };
        let d = Discovery {
            workspace_root: ws,
            ok_dir: Some(dir.join("kit")),
            ok_has_host: true,
            targets: vec![target.clone()],
            ..Discovery::default()
        };
        (d, target)
    }

    #[test]
    fn the_shell_boxes_the_root_and_exports_the_module() {
        let src = shell_source("df-sim-studio", "df_sim_studio::app::workbench_root");
        assert!(src.contains("let root = ::df_sim_studio::app::workbench_root(cx);"));
        assert!(src.contains("inner: Box::new(move || root.clone().into_any_element()),"));
        assert!(src.contains("impl HostView for Shell {"));
        assert!(src.contains(
            r#"static MODULE: Module = Module::new(c"df-sim-studio", c"workbench adapter", Some(&PANEL), None);"#
        ));
        assert!(src
            .contains("#[unsafe(no_mangle)]\npub extern \"C\" fn gedk_module() -> *const Module {"));
        // The schema stays at the trait's default of 0.
        assert!(!src.contains("STATE_SCHEMA"));
        // Braces balance, so the format escapes are right.
        assert_eq!(src.matches('{').count(), src.matches('}').count());
    }

    #[test]
    fn write_adapter_writes_the_crate_and_returns_a_module_target() {
        let dir = temp("write");
        let (d, t) = fixture(&dir);
        let out = write_adapter(&d, &t, &dir.join("adapters")).expect("writes");
        let adir = dir
            .join("adapters")
            .join(path_hash(&d.workspace_root))
            .join("df-sim-studio");
        assert_eq!(
            out,
            Target {
                package: "df-sim-studio-workbench-adapter".into(),
                manifest: adir.join("Cargo.toml"),
                lib_name: "df_sim_studio_workbench_adapter".into(),
                tier: Tier::Module,
                ok_dir: Some(dir.join("kit")),
                ok_has_host: true,
                view: None,
            }
        );
        let toml = fs::read_to_string(adir.join("Cargo.toml")).expect("manifest");
        assert!(toml.contains("name = \"df-sim-studio-workbench-adapter\""));
        assert!(toml.contains("crate-type = [\"cdylib\"]"));
        assert!(toml.contains(&format!(
            "df_sim_studio = {{ package = \"df-sim-studio\", path = \"{}\" }}",
            dir.join("ws/studio").display()
        )));
        assert!(toml.contains(&format!(
            "gedk = {{ path = \"{}\", default-features = false, features = [\"renderer\"] }}",
            dir.join("kit/crates/gedk").display()
        )));
        assert!(toml.trim_end().ends_with("[workspace]"));
        let lib = fs::read_to_string(adir.join("src/lib.rs")).expect("lib");
        assert!(lib.contains("df_sim_studio::app::workbench_root(cx)"));
        assert_eq!(
            fs::read_to_string(adir.join("Cargo.lock")).expect("lock"),
            PATH_LOCK
        );

        // A second write leaves unchanged files alone, so cargo sees no edit.
        let before = fs::metadata(adir.join("src/lib.rs"))
            .and_then(|m| m.modified())
            .expect("mtime");
        std::thread::sleep(std::time::Duration::from_millis(20));
        write_adapter(&d, &t, &dir.join("adapters")).expect("rewrites");
        let after = fs::metadata(adir.join("src/lib.rs"))
            .and_then(|m| m.modified())
            .expect("mtime");
        assert_eq!(before, after);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn each_view_of_an_app_gets_a_host_of_its_own() {
        let dir = temp("views");
        let (d, mut t) = fixture(&dir);
        let view = |id: &str, panel: &str| Target {
            view: Some(id.into()),
            tier: Tier::View {
                panel: panel.into(),
            },
            ..t.clone()
        };
        let out = dir.join("adapters");
        let a = write_adapter(&d, &view("setlist", "crate::views::setlist::Setlist"), &out)
            .expect("writes");
        let b = write_adapter(&d, &view("parts", "crate::views::parts::Parts"), &out)
            .expect("writes");
        assert_eq!(a.package, "df-sim-studio--setlist-workbench-adapter");
        assert_ne!(a.package, b.package);
        assert_ne!(a.manifest, b.manifest);
        assert_eq!(a.tier, Tier::Module);
        let lib = fs::read_to_string(a.manifest.with_file_name("src/lib.rs")).expect("lib");
        assert!(
            lib.contains("PanelApi::of::<df_sim_studio::views::setlist::Setlist>()"),
            "{lib}"
        );
        t = view("setlist", "Setlist>(); evil()");
        let err = write_adapter(&d, &t, &out).expect_err("bad panel");
        assert_eq!(err.kind(), io::ErrorKind::InvalidInput);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn non_adapters_and_bad_roots_are_refused() {
        let dir = temp("refuse");
        let (d, mut t) = fixture(&dir);
        t.tier = Tier::Module;
        let err = write_adapter(&d, &t, &dir.join("a")).expect_err("module target");
        assert_eq!(err.kind(), io::ErrorKind::InvalidInput);
        t.tier = Tier::Adapter {
            root: "app::root(); evil()".into(),
        };
        let err = write_adapter(&d, &t, &dir.join("a")).expect_err("bad root");
        assert_eq!(err.kind(), io::ErrorKind::InvalidInput);
        t.tier = Tier::Adapter {
            root: "app::root".into(),
        };
        // Without a lockfile nothing says which gedk the crate uses.
        fs::remove_file(d.workspace_root.join("Cargo.lock")).expect("remove lock");
        let err = write_adapter(&d, &t, &dir.join("a")).expect_err("no lock");
        assert_eq!(err.kind(), io::ErrorKind::NotFound);
        assert!(
            err.to_string()
                .contains("which gedk df-sim-studio uses"),
            "{err}"
        );
        assert!(!dir.join("a").exists(), "nothing is written");
        t.ok_dir = None;
        let err = write_adapter(&d, &t, &dir.join("a")).expect_err("no gedk");
        assert_eq!(err.kind(), io::ErrorKind::NotFound);
        let _ = fs::remove_dir_all(&dir);
    }

    /// Returns a lockfile where `studio` depends on gedk `dep` and the given
    /// gedk packages (version, source) exist.
    fn lock(dep: &str, oks: &[(&str, Option<&str>)]) -> String {
        let mut s = format!(
            "version = 4\n\n[[package]]\nname = \"studio\"\nversion = \"0.1.0\"\ndependencies = [\n \"{dep}\",\n \"serde\",\n]\n"
        );
        for (version, source) in oks {
            s.push_str(&format!(
                "\n[[package]]\nname = \"gedk\"\nversion = \"{version}\"\n"
            ));
            if let Some(src) = source {
                s.push_str(&format!("source = \"{src}\"\n"));
            }
        }
        s
    }

    #[test]
    fn the_gedk_dependency_names_the_users_source() {
        let ok = Path::new("/kit/crates/gedk");
        let spec = |dep: &str, oks: &[(&str, Option<&String>)]| {
            let oks: Vec<(&str, Option<&str>)> = oks
                .iter()
                .map(|(v, s)| (*v, s.map(String::as_str)))
                .collect();
            let oks = oks.as_slice();
            ok_dependency(&lock(dep, oks), "studio", ok).map_err(|e| (e.kind(), e.to_string()))
        };
        let git = "git+https://github.com/offlineartisan/gedk";
        let (branch, default, tag) = (
            format!("{git}?branch=master#8d298cb0"),
            format!("{git}#8d298cb0"),
            format!("{git}?tag=v1%2Frc#8d298cb0"),
        );
        let sparse = "sparse+https://index.crates.io/".to_owned();
        let alt = "registry+https://my.example/index".to_owned();
        assert_eq!(
            spec("gedk", &[("0.1.0", None)]).as_deref(),
            Ok(r#"path = "/kit/crates/gedk", default-features = false, features = ["renderer"]"#)
        );
        assert_eq!(
            spec("gedk", &[("0.1.0", Some(&branch))]).as_deref(),
            Ok(
                r#"git = "https://github.com/offlineartisan/gedk", branch = "master", default-features = false, features = ["renderer"]"#
            )
        );
        assert_eq!(
            spec("gedk", &[("0.1.0", Some(&default))]).as_deref(),
            Ok(
                r#"git = "https://github.com/offlineartisan/gedk", default-features = false, features = ["renderer"]"#
            )
        );
        assert_eq!(
            spec("gedk", &[("0.1.0", Some(&tag))]).as_deref(),
            Ok(
                r#"git = "https://github.com/offlineartisan/gedk", tag = "v1/rc", default-features = false, features = ["renderer"]"#
            )
        );
        assert_eq!(
            spec(
                "gedk 0.1.0",
                &[("0.1.0", Some(&sparse)), ("0.2.0", None)]
            )
            .as_deref(),
            Ok(r#"version = "=0.1.0", default-features = false, features = ["renderer"]"#)
        );
        // Two copies: the dependency's version and source pick the one the crate uses.
        let rev = format!("{git}?rev=8d298cb0#8d298cb0");
        assert_eq!(
            spec(
                &format!("gedk 0.1.0 ({rev})"),
                &[("0.1.0", None), ("0.1.0", Some(&rev))]
            )
            .as_deref(),
            Ok(
                r#"git = "https://github.com/offlineartisan/gedk", rev = "8d298cb0", default-features = false, features = ["renderer"]"#
            )
        );

        let err = spec("gedk", &[("0.1.0", Some(&alt))]).expect_err("alternate registry");
        assert_eq!(err.0, io::ErrorKind::Unsupported);
        assert!(
            err.1.contains("depend on gedk by path or git"),
            "{}",
            err.1
        );
        for (dep, oks) in [
            ("serde", vec![("0.1.0", None)]),
            ("gedk", vec![]),
            ("gedk", vec![("0.1.0", None), ("0.1.0", Some(&rev))]),
        ] {
            let err = spec(dep, &oks).expect_err("unknown copy");
            assert_eq!(err.0, io::ErrorKind::NotFound, "{dep} {oks:?}");
        }
    }

    /// Runs cargo with `CARGO_HOME` at `home`, so git checkouts stay in the test directory.
    fn cargo(home: &Path, args: &[&str]) -> String {
        let out = std::process::Command::new(crate::workbench::cargo_binary())
            .env("CARGO_HOME", home)
            .args(args)
            .output()
            .expect("cargo runs");
        assert!(
            out.status.success(),
            "cargo {args:?}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8_lossy(&out.stdout).into_owned()
    }

    fn git(dir: &Path, args: &[&str]) -> bool {
        std::process::Command::new("git")
            .current_dir(dir)
            .args(["-c", "user.name=wb", "-c", "user.email=wb@localhost"])
            .args(args)
            .output()
            .is_ok_and(|o| o.status.success())
    }

    #[test]
    fn an_adapter_for_a_git_gedk_resolves_one_gedk() {
        let dir = temp("git");
        // A git repository with gedk under crates/, as the real one is laid out.
        let repo = dir.join("repo");
        let ok = repo.join("crates/gedk");
        fs::create_dir_all(ok.join("src")).expect("ok");
        fs::write(
            ok.join("Cargo.toml"),
            "[package]\nname = \"gedk\"\nversion = \"0.1.0\"\nedition = \"2021\"\n[features]\nrenderer = []\n",
        )
        .expect("ok manifest");
        fs::write(ok.join("src/lib.rs"), "pub struct Context;\n").expect("ok lib");
        if !(git(&repo, &["init", "-q", "-b", "master"])
            && git(&repo, &["add", "."])
            && git(&repo, &["commit", "-q", "-m", "kit"]))
        {
            eprintln!("skipped: git is not available");
            let _ = fs::remove_dir_all(&dir);
            return;
        }
        let app = dir.join("app");
        fs::create_dir_all(app.join("src")).expect("app");
        fs::write(
            app.join("Cargo.toml"),
            format!(
                "[package]\nname = \"studio\"\nversion = \"0.1.0\"\nedition = \"2021\"\n\
                 [package.metadata.workbench]\nroot = \"crate::root\"\n\
                 [dependencies]\ngedk = {{ git = {}, branch = \"master\" }}\n[workspace]\n",
                toml_str(&format!("file://{}", repo.display()))
            ),
        )
        .expect("app manifest");
        fs::write(app.join("src/lib.rs"), "").expect("app lib");
        let home = dir.join("cargo-home");
        let manifest = app.join("Cargo.toml");
        let json = cargo(
            &home,
            &[
                "metadata",
                "--format-version",
                "1",
                "--manifest-path",
                &manifest.to_string_lossy(),
            ],
        );
        let d = super::super::project::parse_metadata(&json).expect("parses");
        assert!(
            d.ok_dir.as_deref().is_some_and(|o| o.starts_with(&home)),
            "{:?}",
            d.ok_dir
        );
        let t = d.targets.first().expect("the adapter target").clone();

        let out = write_adapter(&d, &t, &dir.join("adapters")).expect("writes");
        let toml = fs::read_to_string(&out.manifest).expect("adapter manifest");
        assert!(toml.contains(&format!(
            "gedk = {{ git = {}, branch = \"master\", default-features = false, features = [\"renderer\"] }}",
            toml_str(&format!("file://{}", repo.display()))
        )));
        // A path to the checkout would make cargo resolve a second gedk beside the
        // git one, and the root's Context would not be the shell's.
        let json = cargo(
            &home,
            &[
                "metadata",
                "--offline",
                "--format-version",
                "1",
                "--manifest-path",
                &out.manifest.to_string_lossy(),
            ],
        );
        let v: serde_json::Value = serde_json::from_str(&json).expect("json");
        let oks = v["packages"]
            .as_array()
            .expect("packages")
            .iter()
            .filter(|p| p["name"] == "gedk")
            .count();
        assert_eq!(oks, 1, "the adapter and the app share one gedk");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn an_adapter_keeps_the_projects_patch_to_a_local_gedk() {
        let dir = temp("patch");
        let stub = |at: &Path| {
            fs::create_dir_all(at.join("src")).expect("kit");
            fs::write(
                at.join("Cargo.toml"),
                "[package]\nname = \"gedk\"\nversion = \"0.1.0\"\nedition = \"2021\"\n[features]\nrenderer = []\n",
            )
            .expect("kit manifest");
            fs::write(at.join("src/lib.rs"), "pub struct Context;\n").expect("kit lib");
        };
        let repo = dir.join("repo");
        stub(&repo.join("crates/gedk"));
        if !(git(&repo, &["init", "-q", "-b", "master"])
            && git(&repo, &["add", "."])
            && git(&repo, &["commit", "-q", "-m", "kit"]))
        {
            eprintln!("skipped: git is not available");
            let _ = fs::remove_dir_all(&dir);
            return;
        }
        // The local copy someone develops gedk in, patched over the git one.
        let local = dir.join("local-kit");
        stub(&local);
        let url = toml_str(&format!("file://{}", repo.display()));
        let app = dir.join("app");
        fs::create_dir_all(app.join("src")).expect("app");
        fs::write(
            app.join("Cargo.toml"),
            format!(
                "[package]\nname = \"studio\"\nversion = \"0.1.0\"\nedition = \"2021\"\n\
                 [package.metadata.workbench]\nroot = \"crate::root\"\n\
                 [dependencies]\ngedk = {{ git = {url}, branch = \"master\" }}\n\
                 [workspace]\n\n[patch.{url}]\ngedk = {{ path = \"../local-kit\" }}\n"
            ),
        )
        .expect("app manifest");
        fs::write(app.join("src/lib.rs"), "").expect("app lib");
        let home = dir.join("cargo-home");
        let json = cargo(
            &home,
            &[
                "metadata",
                "--format-version",
                "1",
                "--manifest-path",
                &app.join("Cargo.toml").to_string_lossy(),
            ],
        );
        let d = super::super::project::parse_metadata(&json).expect("parses");
        let t = d.targets.first().expect("the adapter target").clone();

        let out = write_adapter(&d, &t, &dir.join("adapters")).expect("writes");
        let toml = fs::read_to_string(&out.manifest).expect("adapter manifest");
        assert!(
            toml.contains(&format!(
                "[patch.{url}]\ngedk = {{ path = {} }}",
                toml_str(&app.join("../local-kit").to_string_lossy())
            )),
            "{toml}"
        );
        let json = cargo(
            &home,
            &[
                "metadata",
                "--format-version",
                "1",
                "--manifest-path",
                &out.manifest.to_string_lossy(),
            ],
        );
        let v: serde_json::Value = serde_json::from_str(&json).expect("json");
        let oks: Vec<&str> = v["packages"]
            .as_array()
            .expect("packages")
            .iter()
            .filter(|p| p["name"] == "gedk")
            .filter_map(|p| p["manifest_path"].as_str())
            .collect();
        assert_eq!(
            oks.len(),
            1,
            "the adapter and the app share one gedk: {oks:?}"
        );
        assert!(oks[0].contains("local-kit"), "{oks:?}");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn patch_tables_are_copied_with_absolute_paths() {
        let root = Path::new("/ws");
        let text = "[package]\nname = \"x\"\npath = \"not-a-patch\"\n\
                    [patch.crates-io]\n\
                    serde = { path = \"../serde\", version = \"1\" } # local serde\n\
                    path = { path = 'vendor/path' }\n\
                    abs = { path = \"/opt/abs\" }\n\
                    url = { git = \"https://x/path = y\" }\n\
                    [ patch . \"https://github.com/o/gedk\" ]\n\
                    gedk.path = \"crates/gedk\"\n\
                    [patch.crates-io.taffy]\npath = \"third_party/taffy\"\n\
                    [patches]\nnot = \"copied\"\n[profile.dev]\nopt-level = 1\n";
        assert_eq!(
            patch_tables(text, root),
            "[patch.crates-io]\n\
             serde = { path = \"/ws/../serde\", version = \"1\" } # local serde\n\
             path = { path = \"/ws/vendor/path\" }\n\
             abs = { path = \"/opt/abs\" }\n\
             url = { git = \"https://x/path = y\" }\n\
             [ patch . \"https://github.com/o/gedk\" ]\n\
             gedk.path = \"/ws/crates/gedk\"\n\
             [patch.crates-io.taffy]\npath = \"/ws/third_party/taffy\"\n"
        );
        assert_eq!(patch_tables("[workspace]\nmembers = []\n", root), "");
    }

    #[test]
    fn roots_are_qualified_with_the_user_crate() {
        assert_eq!(
            qualified_root("crate::app::root", "studio"),
            "studio::app::root"
        );
        assert_eq!(
            qualified_root("studio::app::root", "studio"),
            "studio::app::root"
        );
        assert_eq!(
            qualified_root("workbench_root", "studio"),
            "studio::workbench_root"
        );
        assert!(is_rust_path("crate::app::workbench_root"));
        assert!(!is_rust_path("crate::"));
        assert!(!is_rust_path("a b"));
    }

    #[test]
    fn toml_strings_escape() {
        assert_eq!(toml_str(r#"a"b\c"#), r#""a\"b\\c""#);
        assert_eq!(toml_str("x\ny"), r#""x\ny""#);
        assert_eq!(c_literal("a\"b"), "a\\\"b");
    }

    #[test]
    fn sandbox_adapter_uses_app_mut_and_falls_back_to_local_path_without_lock_entry() {
        let dir = temp("sandbox-adapter");
        let ok_crate = dir.join("ok/crates/gedk");
        fs::create_dir_all(&ok_crate).expect("ok dir");
        fs::write(
            ok_crate.join("Cargo.toml"),
            "[package]\nname = \"gedk\"\nversion = \"0.1.0\"\n",
        )
        .expect("ok manifest");

        let sb_dir = dir.join("cargo-sb");
        fs::create_dir_all(sb_dir.join("src")).expect("sb dir");
        fs::write(
            sb_dir.join("Cargo.toml"),
            format!(
                "[package]\nname = \"gedk_app\"\nversion = \"0.1.0\"\nedition = \"2024\"\n[dependencies]\ngedk = {{ path = {} }}\n",
                toml_str(&ok_crate.to_string_lossy())
            ),
        )
        .expect("sb manifest");
        // Seed a Cargo.lock that has NO entry for gedk_app (mirrors seeded sandboxes).
        fs::write(
            sb_dir.join("Cargo.lock"),
            "version = 4\n\n[[package]]\nname = \"gedk\"\nversion = \"0.1.0\"\n",
        )
        .expect("lock");

        let d = Discovery {
            apps: Vec::new(),
            workspace_root: sb_dir.clone(),
            ok_dir: Some(dir.join("ok")),
            ok_has_host: true,
            targets: vec![],
            unhostable: vec![],
            watch_roots: vec![],
        };
        let t = Target {
            package: "gedk_app".into(),
            manifest: sb_dir.join("Cargo.toml"),
            lib_name: "gedk_app".into(),
            tier: Tier::Sandbox {
                root: "crate::create_app".into(),
            },
            ok_dir: Some(dir.join("ok")),
            ok_has_host: true,
            view: None,
        };
        let adapters_dir = dir.join("adapters");
        let built = write_adapter(&d, &t, &adapters_dir).expect("write sandbox adapter");
        assert_eq!(built.tier, Tier::Module);
        assert_eq!(built.package, "gedk_app-workbench-adapter");

        let adapter_dir = built.manifest.parent().expect("parent");
        let lib_src = fs::read_to_string(adapter_dir.join("src/lib.rs")).expect("lib.rs");
        assert!(
            lib_src.contains("gedk_app::create_app(cx.app_mut())"),
            "expected cx.app_mut() call in sandbox adapter, got:\n{lib_src}"
        );
        let cargo_toml = fs::read_to_string(&built.manifest).expect("Cargo.toml");
        assert!(
            cargo_toml.contains(&ok_crate.to_string_lossy().to_string()),
            "expected local gedk path fallback in adapter Cargo.toml:\n{cargo_toml}"
        );

        assert!(!lib_src.contains("gedk_window_size_v1"));
        assert!(!lib_src.contains("::workbench_state::"));
        fs::write(sb_dir.join("src/lib.rs"), "pub mod workbench_state;\npub fn window_options() -> WindowOptions { todo!() }").unwrap();
        write_adapter(&d,&t,&adapters_dir).unwrap();
        let hooks = fs::read_to_string(adapter_dir.join("src/lib.rs")).unwrap();
        assert!(hooks.contains("gedk_window_size_v1"));
        assert!(hooks.contains("gedk_app::workbench_state::save"));
        assert!(hooks.contains("gedk_app::workbench_state::restore"));
        assert!(hooks.contains("gedk_app::workbench_state::SCHEMA"));

        // Also succeeds when Cargo.lock is completely absent for a sandbox.
        fs::remove_file(sb_dir.join("Cargo.lock")).expect("rm lock");
        let built2 = write_adapter(&d, &t, &adapters_dir).expect("write without lock");
        assert_eq!(built2.package, built.package);

        let _ = fs::remove_dir_all(&dir);
    }
}
