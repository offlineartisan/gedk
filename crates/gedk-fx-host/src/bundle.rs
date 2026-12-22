use std::fs;
use std::path::{Path, PathBuf};

use crate::error::HostError;
use crate::types::PluginFormat;

/// Resolved bundle path, binary path, and format for a `.clap` or `.vst3` plug-in.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolvedBundle {
    pub format: PluginFormat,
    pub bundle_path: PathBuf,
    pub binary_path: PathBuf,
}

/// Detects the plug-in format from the file or directory extension.
pub fn detect_format(path: &Path) -> Option<PluginFormat> {
    let ext = path.extension()?.to_str()?.to_ascii_lowercase();
    match ext.as_str() {
        "clap" => Some(PluginFormat::Clap),
        "vst3" => Some(PluginFormat::Vst3),
        _ => None,
    }
}

/// Resolves a `.clap` or `.vst3` bundle path to its loadable dynamic library.
pub fn resolve_bundle(
    path: &Path,
    explicit_format: Option<PluginFormat>,
) -> Result<ResolvedBundle, HostError> {
    if !path.exists() {
        return Err(HostError::BundleNotFound(path.to_path_buf()));
    }

    let format = explicit_format
        .or_else(|| detect_format(path))
        .ok_or_else(|| HostError::UnsupportedFormat(path.to_path_buf()))?;

    let binary_path = match format {
        PluginFormat::Clap => resolve_clap_binary(path)?,
        PluginFormat::Vst3 => resolve_vst3_binary(path)?,
    };

    Ok(ResolvedBundle {
        format,
        bundle_path: path.to_path_buf(),
        binary_path,
    })
}

/// Lists `.clap` and `.vst3` bundles in a directory (including nested vendor folders), sorted by path.
pub fn discover_bundles(dir: &Path) -> Vec<PathBuf> {
    let mut found = Vec::new();
    let mut stack = vec![dir.to_path_buf()];
    while let Some(current) = stack.pop() {
        let Ok(entries) = fs::read_dir(&current) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if detect_format(&path).is_some() {
                found.push(path);
            } else if path.is_dir() {
                stack.push(path);
            }
        }
    }
    found.sort();
    found.dedup();
    found
}

/// Returns standard OS directories searched for CLAP and VST3 plug-in bundles.
pub fn standard_plugin_dirs() -> Vec<PathBuf> {
    let mut dirs = Vec::new();
    if cfg!(target_os = "macos") {
        dirs.push(PathBuf::from("/Library/Audio/Plug-Ins/CLAP"));
        dirs.push(PathBuf::from("/Library/Audio/Plug-Ins/VST3"));
        if let Some(home) = std::env::var_os("HOME").map(PathBuf::from) {
            dirs.push(home.join("Library/Audio/Plug-Ins/CLAP"));
            dirs.push(home.join("Library/Audio/Plug-Ins/VST3"));
        }
    } else if cfg!(target_os = "windows") {
        if let Some(common) = std::env::var_os("COMMONPROGRAMFILES").map(PathBuf::from) {
            dirs.push(common.join("CLAP"));
            dirs.push(common.join("VST3"));
        } else {
            dirs.push(PathBuf::from(r"C:\Program Files\Common Files\CLAP"));
            dirs.push(PathBuf::from(r"C:\Program Files\Common Files\VST3"));
        }
        if let Some(local) = std::env::var_os("LOCALAPPDATA").map(PathBuf::from) {
            dirs.push(local.join("Programs/Common/CLAP"));
            dirs.push(local.join("Programs/Common/VST3"));
        }
    } else {
        dirs.push(PathBuf::from("/usr/lib/clap"));
        dirs.push(PathBuf::from("/usr/local/lib/clap"));
        dirs.push(PathBuf::from("/usr/lib/vst3"));
        dirs.push(PathBuf::from("/usr/local/lib/vst3"));
        if let Some(home) = std::env::var_os("HOME").map(PathBuf::from) {
            dirs.push(home.join(".clap"));
            dirs.push(home.join(".vst3"));
        }
    }
    dirs
}

fn resolve_clap_binary(bundle: &Path) -> Result<PathBuf, HostError> {
    if bundle.is_file() {
        return Ok(bundle.to_path_buf());
    }
    if cfg!(target_os = "macos") {
        return resolve_macos_bundle_binary(bundle);
    }
    Err(HostError::BundleNotFound(bundle.to_path_buf()))
}

fn resolve_vst3_binary(bundle: &Path) -> Result<PathBuf, HostError> {
    if bundle.is_file() {
        return Ok(bundle.to_path_buf());
    }
    if cfg!(target_os = "macos") {
        return resolve_macos_bundle_binary(bundle);
    }
    let contents = bundle.join("Contents");
    if cfg!(target_os = "windows") {
        if let Some(found) = find_first_matching_file(&contents, &["vst3", "dll"]) {
            return Ok(found);
        }
    } else if let Some(found) = find_first_matching_file(&contents, &["so"]) {
        return Ok(found);
    }
    Err(HostError::BundleNotFound(bundle.to_path_buf()))
}

fn resolve_macos_bundle_binary(bundle: &Path) -> Result<PathBuf, HostError> {
    let macos_dir = bundle.join("Contents").join("MacOS");
    let info_plist = bundle.join("Contents").join("Info.plist");
    if let Ok(plist_text) = fs::read_to_string(&info_plist)
        && let Some(exec_name) = parse_plist_string(&plist_text, "CFBundleExecutable")
    {
        let candidate = macos_dir.join(exec_name);
        if candidate.is_file() {
            return Ok(candidate);
        }
    }

    if let Some(stem) = bundle.file_stem() {
        let candidate = macos_dir.join(stem);
        if candidate.is_file() {
            return Ok(candidate);
        }
    }

    if let Ok(entries) = fs::read_dir(&macos_dir) {
        let mut files: Vec<PathBuf> = entries
            .flatten()
            .map(|e| e.path())
            .filter(|p| p.is_file())
            .collect();
        files.sort();
        if let Some(first) = files.into_iter().next() {
            return Ok(first);
        }
    }

    Err(HostError::BundleNotFound(bundle.to_path_buf()))
}

fn parse_plist_string(plist: &str, key: &str) -> Option<String> {
    let key_tag = format!("<key>{key}</key>");
    let start = plist.find(&key_tag)? + key_tag.len();
    let rest = &plist[start..];
    let str_open = rest.find("<string>")? + "<string>".len();
    let after_open = &rest[str_open..];
    let str_close = after_open.find("</string>")?;
    let value = after_open[..str_close].trim();
    if value.is_empty() {
        None
    } else {
        Some(value.to_string())
    }
}

fn find_first_matching_file(root: &Path, extensions: &[&str]) -> Option<PathBuf> {
    let mut stack = vec![root.to_path_buf()];
    let mut matches = Vec::new();
    while let Some(dir) = stack.pop() {
        let Ok(entries) = fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_dir() {
                stack.push(path);
            } else if path.is_file()
                && let Some(ext) = path.extension().and_then(|e| e.to_str())
                && extensions.iter().any(|want| ext.eq_ignore_ascii_case(want))
            {
                matches.push(path);
            }
        }
    }
    matches.sort();
    matches.into_iter().next()
}
