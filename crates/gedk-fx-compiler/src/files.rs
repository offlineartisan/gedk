//! The file rules that the command-line tool and the REAPER extension share: which files in a
//! source folder are effects, and when a JSFX file may be replaced. Both tools build through
//! these functions, so they write identical files.

use std::fs;
use std::path::{Path, PathBuf};

use crate::{HEADER_MARKER, RUST_DSP_HEADER_MARKER};

/// Canonical entry file name for a folder plug-in (`<dir>/index.gedk`).
pub const INDEX_FILE_NAME: &str = "index.gedk";

/// True when `name` ends with `.gedk`.
pub fn has_source_extension(name: &str) -> bool {
    name.ends_with(".gedk")
}

/// Strips a trailing `.gedk` extension from `name`.
pub fn strip_source_extension(name: &str) -> Option<&str> {
    name.strip_suffix(".gedk")
}

/// True when `name` ends with the removed `.fxui` extension (including `.stories.fxui`).
pub fn is_fxui_extension(name: &str) -> bool {
    name.ends_with(".fxui")
}

/// True when `path` has the removed `.fxui` extension (including `.stories.fxui`).
pub fn is_fxui_path(path: &Path) -> bool {
    path.file_name()
        .and_then(|n| n.to_str())
        .is_some_and(is_fxui_extension)
}

/// Formats the rename guidance for a removed `.fxui` file or specifier.
pub fn fxui_rename_message(name: &str) -> String {
    let target = name
        .strip_suffix(".fxui")
        .map_or_else(|| format!("{name}.gedk"), |stem| format!("{stem}.gedk"));
    format!(
        "`.fxui` was removed; rename `{name}` to `{target}` (or run `scripts/migrate-gedk-extensions`)"
    )
}

/// True when `name` ends with `.ts` or `.tsx`, excluding `.d.ts`.
pub fn is_legacy_ts_extension(name: &str) -> bool {
    !name.ends_with(".d.ts") && (name.ends_with(".ts") || name.ends_with(".tsx"))
}

/// True when `name` ends with a legacy `.ts`, `.tsx`, `.js`, `.jsx`, or `.fxui` extension.
pub fn is_legacy_import_extension(name: &str) -> bool {
    name.ends_with(".ts")
        || name.ends_with(".tsx")
        || name.ends_with(".js")
        || name.ends_with(".jsx")
        || name.ends_with(".fxui")
}

/// True for a `.gedk` source file (including shared modules).
pub fn is_source_file(path: &Path) -> bool {
    let name = path.file_name().and_then(|n| n.to_str()).unwrap_or("");
    path.is_file() && has_source_extension(name)
}

/// True for a `.gedk` file that is not a Storybook story.
pub fn is_effect_file(path: &Path) -> bool {
    let name = path.file_name().and_then(|n| n.to_str()).unwrap_or("");
    path.is_file() && has_source_extension(name) && !name.ends_with(".stories.gedk")
}

/// True when `path` is a folder plug-in directory containing `index.gedk`.
pub fn is_folder_plugin_dir(path: &Path) -> bool {
    path.is_dir() && path.join(INDEX_FILE_NAME).is_file()
}

/// True when `path`'s file name is `index.gedk`.
pub fn is_index_file(path: &Path) -> bool {
    path.file_name().and_then(|n| n.to_str()) == Some(INDEX_FILE_NAME)
}

/// The entry modules at the top level of a source folder, sorted by name.
pub fn effect_files(folder: &Path) -> std::io::Result<Vec<PathBuf>> {
    let mut found: Vec<PathBuf> = fs::read_dir(folder)?
        .filter_map(|e| e.ok().map(|e| e.path()))
        .filter(|p| is_effect_file(p))
        .collect();
    found.sort();
    Ok(found)
}

fn should_skip_dir(path: &Path) -> bool {
    let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
        return true;
    };
    name.starts_with('.') || matches!(name, "node_modules" | "target" | "dist" | "build")
}

/// Immediate `<subdir>/index.gedk` folder plug-in entries under `folder`, sorted by path.
/// Skips tooling directories (`should_skip_dir`) and library subfolders without `index.gedk`.
pub fn folder_plugin_entries(folder: &Path) -> std::io::Result<Vec<PathBuf>> {
    let mut found: Vec<PathBuf> = fs::read_dir(folder)?
        .filter_map(|e| e.ok().map(|e| e.path()))
        .filter(|p| p.is_dir() && !should_skip_dir(p) && is_folder_plugin_dir(p))
        .map(|p| p.join(INDEX_FILE_NAME))
        .collect();
    found.sort();
    Ok(found)
}

/// Top-level `.fxui` and `.stories.fxui` files in a source folder, sorted by name.
pub fn fxui_files(folder: &Path) -> std::io::Result<Vec<PathBuf>> {
    let mut found: Vec<PathBuf> = fs::read_dir(folder)?
        .filter_map(|e| e.ok().map(|e| e.path()))
        .filter(|p| p.is_file() && is_fxui_path(p))
        .collect();
    found.sort();
    Ok(found)
}

fn dir_stem(dir: &Path) -> Option<String> {
    if let Some(name) = dir.file_name().and_then(|n| n.to_str())
        && !name.is_empty()
        && name != "."
        && name != ".."
    {
        return Some(name.to_string());
    }
    let abs = if dir.as_os_str().is_empty() {
        std::env::current_dir().ok()?
    } else {
        fs::canonicalize(dir).ok()?
    };
    abs.file_name()
        .and_then(|n| n.to_str())
        .filter(|n| !n.is_empty())
        .map(str::to_string)
}

/// The effect name of an entry module: its file name without `.gedk`, or its enclosing folder
/// name when the entry file is `index.gedk` (never `"index"` when a folder name is known).
pub fn effect_name(entry: &Path) -> String {
    let name = entry.file_name().and_then(|n| n.to_str()).unwrap_or("");
    if name == INDEX_FILE_NAME
        && let Some(parent) = entry.parent()
        && let Some(folder_name) = dir_stem(parent)
    {
        return folder_name;
    }
    strip_source_extension(name).unwrap_or(name).to_string()
}

/// Resolves the logical effect/plug-in stem for `(source_root, entry_id)`.
/// For folder plug-ins (`index.gedk`), always derives the stem from the plug-in's folder name.
pub fn effect_name_in_root(source_root: &Path, entry_id: &str) -> String {
    let entry_path = Path::new(entry_id);
    if is_index_file(entry_path) {
        let full = source_root.join(entry_path);
        if let Some(parent) = full.parent()
            && let Some(folder_name) = dir_stem(parent)
        {
            return folder_name;
        }
        if let Some(folder_name) = dir_stem(source_root) {
            return folder_name;
        }
    }
    effect_name(entry_path)
}

/// Derives an effect stem from a logical module id string (e.g. `"foo.gedk"` -> `"foo"`,
/// `"foo/index.gedk"` -> `"foo"`).
pub fn entry_stem_from_id(entry: &str) -> String {
    let normalized = entry.replace('\\', "/");
    let mut parts = normalized.rsplit('/');
    let file = parts.next().unwrap_or(normalized.as_str());
    if file == INDEX_FILE_NAME
        && let Some(parent) = parts.next()
        && !parent.is_empty()
        && parent != "."
        && parent != ".."
    {
        return parent.to_string();
    }
    strip_source_extension(file).unwrap_or(file).to_string()
}

/// What [`write_generated`] did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WriteOutcome {
    Written,
    Unchanged,
}

/// Writes generated output, replacing the target only if it already starts with
/// `marker`. The write goes to a temporary file first, so a reader never sees
/// half a file.
pub fn write_generated_with_marker(
    target: &Path,
    content: &str,
    marker: &str,
    tmp_ext: &str,
) -> Result<WriteOutcome, String> {
    if let Ok(existing) = fs::read_to_string(target) {
        if !existing.starts_with(marker) {
            return Err(format!(
                "refusing to overwrite `{}`: it was not generated by gedk",
                target.display()
            ));
        }
        if existing == content {
            return Ok(WriteOutcome::Unchanged);
        }
    }
    let dir = target.parent().unwrap_or(Path::new("."));
    fs::create_dir_all(dir).map_err(|e| format!("cannot create `{}`: {e}", dir.display()))?;
    let tmp = target.with_extension(tmp_ext);
    fs::write(&tmp, content).map_err(|e| format!("cannot write `{}`: {e}", tmp.display()))?;
    fs::rename(&tmp, target).map_err(|e| format!("cannot write `{}`: {e}", target.display()))?;
    Ok(WriteOutcome::Written)
}

/// Writes generated JSFX, replacing the target only if gedk generated it. The write goes to a
/// temporary file first, so a reader never sees half a file.
pub fn write_generated(target: &Path, jsfx: &str) -> Result<WriteOutcome, String> {
    write_generated_with_marker(target, jsfx, HEADER_MARKER, "jsfx.tmp")
}

/// Writes staged sibling audio assets alongside a generated `.jsfx` file.
/// Skips rewriting files whose bytes are already identical.
pub fn write_staged_assets(
    jsfx_target: &Path,
    assets: &[crate::StagedAsset],
) -> Result<(), String> {
    let base_dir = jsfx_target.parent().unwrap_or(Path::new("."));
    for asset in assets {
        let dst = base_dir.join(&asset.relative_path);
        if let Ok(existing) = fs::read(&dst)
            && existing == asset.bytes
        {
            continue;
        }
        if let Some(parent) = dst.parent() {
            fs::create_dir_all(parent)
                .map_err(|e| format!("cannot create `{}`: {e}", parent.display()))?;
        }
        let tmp = dst.with_extension("wav.tmp");
        fs::write(&tmp, &asset.bytes)
            .map_err(|e| format!("cannot write `{}`: {e}", tmp.display()))?;
        fs::rename(&tmp, &dst)
            .map_err(|e| format!("cannot write `{}`: {e}", dst.display()))?;
    }
    Ok(())
}

/// Writes generated native Rust DSP, replacing the target only if gedk generated it.
pub fn write_generated_rust_dsp(target: &Path, rust: &str) -> Result<WriteOutcome, String> {
    write_generated_with_marker(target, rust, RUST_DSP_HEADER_MARKER, "rs.tmp")
}
