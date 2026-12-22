//! Repository build map (`gedk.map`) parsing, enclosing repository lookup, and CLI target resolution.

use std::fs;
use std::path::{Path, PathBuf};

use crate::files::{
    effect_files, fxui_files, fxui_rename_message, is_effect_file, is_fxui_path,
    is_legacy_ts_extension,
};

/// File name of a repository build map.
pub const BUILD_MAP_FILE: &str = "gedk.map";

/// One `src -> out` mapping resolved relative to the build map's folder.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BuildMapEntry {
    pub source: PathBuf,
    pub out: PathBuf,
}

/// One resolved effect entry to compile or build.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EffectTarget {
    pub source_root: PathBuf,
    pub entry_id: String,
    pub out_dir: Option<PathBuf>,
}

/// Classification of a user-supplied target path.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TargetKind {
    /// A source folder (including one that also contains `gedk.map` alongside top-level effects).
    SourceFolder,
    /// A directory containing `gedk.map` with no top-level effect files.
    BuildMapDir,
    /// A `gedk.map` or `*.map` file.
    BuildMapFile,
    /// A single `.gedk` effect entry file.
    EffectFile,
}

/// True when `path`'s file name is `gedk.map` (regardless of whether it exists on disk).
pub fn is_build_map_name(path: &Path) -> bool {
    path.file_name().and_then(|n| n.to_str()) == Some(BUILD_MAP_FILE)
}

/// True when `path` is an existing `gedk.map` or `*.map` file on disk.
pub fn is_build_map_file(path: &Path) -> bool {
    path.is_file()
        && (is_build_map_name(path) || path.extension().and_then(|e| e.to_str()) == Some("map"))
}

/// True when `path` has a legacy `.ts` or `.tsx` file name (excluding `.d.ts`).
pub fn is_legacy_ts_path(path: &Path) -> bool {
    let name = path.file_name().and_then(|n| n.to_str()).unwrap_or("");
    is_legacy_ts_extension(name)
}

/// Formats the user-facing error for a rejected legacy `.ts` or `.tsx` path.
pub fn legacy_ts_error(path: &Path) -> String {
    format!(
        "`{}` uses `.ts` or `.tsx`; gedk does not compile `.ts` or `.tsx` files (use `.gedk`)",
        path.display()
    )
}

/// True when `path` is a common tooling or build output directory skipped during traversal.
pub fn should_skip_dir(path: &Path) -> bool {
    let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
        return false;
    };
    matches!(
        name,
        ".git" | ".gedk" | ".gedk-cache" | "node_modules" | "target" | "dist"
    )
}

/// Parses `src -> out` mappings from `gedk.map` text relative to `map_dir`.
///
/// Blank lines and `#` comments are ignored. Both sides of `->` are trimmed and must be non-empty.
pub fn parse_build_map(text: &str, map_dir: &Path) -> Vec<BuildMapEntry> {
    text.lines()
        .map(str::trim)
        .filter(|line| !line.is_empty() && !line.starts_with('#'))
        .filter_map(|line| line.split_once("->"))
        .map(|(src, out)| (src.trim(), out.trim()))
        .filter(|(src, out)| !src.is_empty() && !out.is_empty())
        .map(|(src, out)| BuildMapEntry {
            source: map_dir.join(src),
            out: map_dir.join(out),
        })
        .collect()
}

/// Reads and parses a `gedk.map` file, failing when it cannot be read or defines no mappings.
pub fn read_build_map(map_path: &Path) -> Result<Vec<BuildMapEntry>, String> {
    let text = fs::read_to_string(map_path)
        .map_err(|e| format!("cannot read `{}`: {e}", map_path.display()))?;
    let map_dir = map_path
        .parent()
        .filter(|d| !d.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    let entries = parse_build_map(&text, map_dir);
    if entries.is_empty() {
        return Err(format!(
            "`{}` contains no `src -> out` mappings",
            map_path.display()
        ));
    }
    Ok(entries)
}

/// Finds the nearest ancestor folder of `start` (inclusive) that contains `gedk.map`.
///
/// When `start` is a file path, search begins at its parent folder.
pub fn find_enclosing_repo(start: &Path) -> Option<PathBuf> {
    let dir = if start.as_os_str().is_empty() {
        Path::new(".")
    } else if start.is_file() {
        start
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or_else(|| Path::new("."))
    } else {
        start
    };
    if let Some(found) = dir.ancestors().find(|a| a.join(BUILD_MAP_FILE).is_file()) {
        return Some(if found.as_os_str().is_empty() {
            PathBuf::from(".")
        } else {
            found.to_path_buf()
        });
    }
    if !dir.is_absolute() {
        let abs = fs::canonicalize(dir).ok()?;
        return abs
            .ancestors()
            .find(|a| a.join(BUILD_MAP_FILE).is_file())
            .map(Path::to_path_buf);
    }
    None
}

/// Classifies a CLI target path or returns a clear error message.
pub fn classify_target(path: &Path) -> Result<TargetKind, String> {
    if path.is_dir() {
        let has_top_level_effects = effect_files(path).is_ok_and(|files| !files.is_empty());
        if path.join(BUILD_MAP_FILE).is_file() && !has_top_level_effects {
            Ok(TargetKind::BuildMapDir)
        } else {
            Ok(TargetKind::SourceFolder)
        }
    } else if is_effect_file(path) {
        Ok(TargetKind::EffectFile)
    } else if is_build_map_file(path) {
        Ok(TargetKind::BuildMapFile)
    } else if is_fxui_path(path) {
        Err(fxui_rename_message(&path.display().to_string()))
    } else if is_legacy_ts_path(path) {
        Err(legacy_ts_error(path))
    } else {
        Err(format!(
            "`{}` is not a folder, a .gedk file, or a gedk.map file",
            path.display()
        ))
    }
}

/// Top-level `.gedk` effect files plus any leftover `.fxui` / `.stories.fxui` files in `folder`,
/// sorted by path so folder discovery never skips `.fxui` silently.
fn folder_effect_entries(folder: &Path) -> std::io::Result<Vec<PathBuf>> {
    let mut found = effect_files(folder)?;
    found.extend(fxui_files(folder)?);
    found.sort();
    Ok(found)
}

/// Expands a single file, source folder, `gedk.map` file, or repository folder containing
/// `gedk.map` into its effect targets.
pub fn resolve_effect_targets(path: &Path) -> Result<Vec<EffectTarget>, String> {
    match classify_target(path)? {
        TargetKind::SourceFolder => {
            let found = folder_effect_entries(path)
                .map_err(|e| format!("cannot read `{}`: {e}", path.display()))?;
            Ok(found
                .into_iter()
                .map(|f| EffectTarget {
                    source_root: path.to_path_buf(),
                    entry_id: f.file_name().unwrap().to_string_lossy().into_owned(),
                    out_dir: None,
                })
                .collect())
        }
        TargetKind::BuildMapDir => {
            let mut out = expand_build_map_targets(&path.join(BUILD_MAP_FILE))?;
            let root_fxui =
                fxui_files(path).map_err(|e| format!("cannot read `{}`: {e}", path.display()))?;
            let root_canon = fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
            for f in root_fxui {
                let entry_id = f.file_name().unwrap().to_string_lossy().into_owned();
                let already_listed = out.iter().any(|t| {
                    t.entry_id == entry_id
                        && fs::canonicalize(&t.source_root)
                            .unwrap_or_else(|_| t.source_root.clone())
                            == root_canon
                });
                if !already_listed {
                    out.push(EffectTarget {
                        source_root: path.to_path_buf(),
                        entry_id,
                        out_dir: None,
                    });
                }
            }
            Ok(out)
        }
        TargetKind::BuildMapFile => expand_build_map_targets(path),
        TargetKind::EffectFile => {
            let source_root = path
                .parent()
                .filter(|p| !p.as_os_str().is_empty())
                .map(Path::to_path_buf)
                .unwrap_or_else(|| PathBuf::from("."));
            let entry_id = path.file_name().unwrap().to_string_lossy().into_owned();
            Ok(vec![EffectTarget {
                source_root,
                entry_id,
                out_dir: None,
            }])
        }
    }
}

fn expand_build_map_targets(map_path: &Path) -> Result<Vec<EffectTarget>, String> {
    let mappings = read_build_map(map_path)?;
    let mut out = Vec::new();
    for entry in mappings {
        let found = folder_effect_entries(&entry.source).map_err(|e| {
            format!(
                "cannot read `{}` from `{}`: {e}",
                entry.source.display(),
                map_path.display()
            )
        })?;
        for f in found {
            let entry_id = f.file_name().unwrap().to_string_lossy().into_owned();
            out.push(EffectTarget {
                source_root: entry.source.clone(),
                entry_id,
                out_dir: Some(entry.out.clone()),
            });
        }
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::sync::Mutex;

    use super::*;
    use crate::{FsModules, ModuleSource};

    static CWD_LOCK: Mutex<()> = Mutex::new(());

    struct CwdGuard {
        prev: PathBuf,
    }

    impl CwdGuard {
        fn enter(dir: &Path) -> Self {
            let prev = std::env::current_dir().expect("read current_dir");
            std::env::set_current_dir(dir).expect("set current_dir");
            Self { prev }
        }
    }

    impl Drop for CwdGuard {
        fn drop(&mut self) {
            let _ = std::env::set_current_dir(&self.prev);
        }
    }

    fn write_file(root: &Path, rel: &str, text: &str) -> PathBuf {
        let path = root.join(rel);
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).unwrap();
        }
        fs::write(&path, text).unwrap();
        path
    }

    #[test]
    fn parse_build_map_handles_comments_whitespace_relative_paths_and_rejects_empty_sides() {
        let text = "\n\
            # leading comment\n\
              # indented comment\n\
            src/a -> out/a\n\
              src/b  ->   out/b  \n\
            src/missing_rhs ->\n\
            src/blank_rhs ->   \n\
            -> out/missing_lhs\n\
            no_arrow_here\n\
            src/c -> out/c/sub\n";

        let entries = parse_build_map(text, Path::new("/repo"));
        assert_eq!(
            entries,
            vec![
                BuildMapEntry {
                    source: PathBuf::from("/repo/src/a"),
                    out: PathBuf::from("/repo/out/a"),
                },
                BuildMapEntry {
                    source: PathBuf::from("/repo/src/b"),
                    out: PathBuf::from("/repo/out/b"),
                },
                BuildMapEntry {
                    source: PathBuf::from("/repo/src/c"),
                    out: PathBuf::from("/repo/out/c/sub"),
                },
            ]
        );
    }

    #[test]
    fn find_enclosing_repo_is_inclusive_while_fs_modules_preserves_strict_ancestor_lookup() {
        let dir = tempfile::tempdir().unwrap();
        let repo = dir.path().join("repo");
        write_file(&repo, "gedk.map", "src/fx -> out/fx\n");
        let effect = write_file(&repo, "src/fx/gain.gedk", "export function sample() {}\n");
        let outside = dir.path().join("outside");
        fs::create_dir_all(&outside).unwrap();

        assert_eq!(find_enclosing_repo(&repo), Some(repo.clone()));
        assert_eq!(
            find_enclosing_repo(&repo.join("src/fx")),
            Some(repo.clone())
        );
        assert_eq!(find_enclosing_repo(&effect), Some(repo.clone()));
        assert_eq!(find_enclosing_repo(&outside), None);

        // FsModules keeps strict-ancestor behavior: `repo` itself is not inside a parent repo,
        // whereas `repo/src/fx` resolves `repository_path() == Some(["src", "fx"])`.
        assert_eq!(FsModules::new(&repo).repository_path(), None);
        assert_eq!(
            FsModules::new(repo.join("src/fx")).repository_path(),
            Some(vec!["src".to_string(), "fx".to_string()])
        );
    }

    #[test]
    fn resolve_effect_targets_handles_bare_filename_with_dot_root() {
        let _lock = CWD_LOCK.lock().unwrap();
        let dir = tempfile::tempdir().unwrap();
        write_file(dir.path(), "gain.gedk", "export function sample() {}\n");

        let _guard = CwdGuard::enter(dir.path());
        let targets = resolve_effect_targets(Path::new("gain.gedk")).expect("bare file resolves");
        assert_eq!(
            targets,
            vec![EffectTarget {
                source_root: PathBuf::from("."),
                entry_id: "gain.gedk".to_string(),
                out_dir: None,
            }]
        );
    }

    #[test]
    fn resolve_effect_targets_expands_folder_map_file_and_repo_directory() {
        let dir = tempfile::tempdir().unwrap();
        let repo = dir.path().join("repo");
        let map = write_file(&repo, "gedk.map", "# map\nsrc/a -> out/a\nsrc/b -> out/b\n");
        write_file(&repo, "src/a/one.gedk", "export function sample() {}\n");
        write_file(&repo, "src/a/one.stories.gedk", "");
        write_file(&repo, "src/a/lib/shared.gedk", "");
        write_file(&repo, "src/b/two.gedk", "export function sample() {}\n");

        // Plain source folder
        let folder_targets =
            resolve_effect_targets(&repo.join("src/a")).expect("plain source folder");
        assert_eq!(
            folder_targets,
            vec![EffectTarget {
                source_root: repo.join("src/a"),
                entry_id: "one.gedk".to_string(),
                out_dir: None,
            }]
        );

        // Explicit gedk.map file
        let expected_mapped = vec![
            EffectTarget {
                source_root: repo.join("src/a"),
                entry_id: "one.gedk".to_string(),
                out_dir: Some(repo.join("out/a")),
            },
            EffectTarget {
                source_root: repo.join("src/b"),
                entry_id: "two.gedk".to_string(),
                out_dir: Some(repo.join("out/b")),
            },
        ];
        assert_eq!(
            resolve_effect_targets(&map).expect("gedk.map file"),
            expected_mapped
        );

        // Directory containing gedk.map resolves identically to passing gedk.map
        assert_eq!(
            resolve_effect_targets(&repo).expect("repo dir containing gedk.map"),
            expected_mapped
        );
    }

    #[test]
    fn dir_with_both_build_map_and_top_level_effects_is_treated_as_source_folder() {
        let dir = tempfile::tempdir().unwrap();
        let mixed = dir.path().join("mixed");
        let map = write_file(&mixed, "gedk.map", "sub -> out/sub\n");
        write_file(&mixed, "top.gedk", "export function sample() {}\n");
        write_file(&mixed, "sub/mapped.gedk", "export function sample() {}\n");

        assert_eq!(classify_target(&mixed).unwrap(), TargetKind::SourceFolder);
        assert_eq!(
            resolve_effect_targets(&mixed).expect("mixed dir resolves top-level effects"),
            vec![EffectTarget {
                source_root: mixed.clone(),
                entry_id: "top.gedk".to_string(),
                out_dir: None,
            }]
        );

        // Passing gedk.map explicitly still expands the build map.
        assert_eq!(classify_target(&map).unwrap(), TargetKind::BuildMapFile);
        assert_eq!(
            resolve_effect_targets(&map).expect("explicit gedk.map expands mappings"),
            vec![EffectTarget {
                source_root: mixed.join("sub"),
                entry_id: "mapped.gedk".to_string(),
                out_dir: Some(mixed.join("out/sub")),
            }]
        );
    }

    #[test]
    fn resolve_effect_targets_rejects_legacy_ts_tsx_and_empty_maps() {
        let dir = tempfile::tempdir().unwrap();
        let legacy_ts = write_file(dir.path(), "fx/old.ts", "");
        let legacy_tsx = write_file(dir.path(), "fx/old.tsx", "");
        let empty_map = write_file(dir.path(), "gedk.map", "# only comments\nsrc ->\n");

        for legacy in [&legacy_ts, &legacy_tsx] {
            let err = resolve_effect_targets(legacy).expect_err("legacy extension must error");
            assert!(
                err.contains(".gedk") && !err.contains(".fxui"),
                "expected .gedk-only guidance in error: {err}"
            );
        }
        let removed_fxui = write_file(dir.path(), "fx/old.fxui", "");
        let fxui_err = resolve_effect_targets(&removed_fxui).expect_err("removed .fxui must error");
        assert!(
            fxui_err.contains("rename")
                && fxui_err.contains(".gedk")
                && fxui_err.contains("migrate-gedk-extensions"),
            "expected .fxui rename guidance in error: {fxui_err}"
        );
        assert!(!is_legacy_ts_path(Path::new("gedk.d.ts")));

        let map_err = resolve_effect_targets(&empty_map).expect_err("empty map must error");
        assert!(
            map_err.contains("contains no `src -> out` mappings"),
            "unexpected empty-map error: {map_err}"
        );
    }

    #[test]
    fn build_map_dir_with_root_fxui_story_still_visits_mapped_folders_and_reports_root_fxui() {
        let dir = tempfile::tempdir().unwrap();
        write_file(dir.path(), "gedk.map", "src/fx -> out/fx\n");
        write_file(
            dir.path(),
            "src/fx/gain.gedk",
            "export function sample() {}\n",
        );
        write_file(
            dir.path(),
            "old.stories.fxui",
            "export function Default() {}\n",
        );

        assert_eq!(
            classify_target(dir.path()).unwrap(),
            TargetKind::BuildMapDir
        );
        let targets = resolve_effect_targets(dir.path()).unwrap();
        let entries: Vec<&str> = targets.iter().map(|t| t.entry_id.as_str()).collect();
        assert!(
            entries.contains(&"gain.gedk"),
            "mapped effects must still be visited: {targets:?}"
        );
        assert!(
            entries.contains(&"old.stories.fxui"),
            "root legacy .fxui must also be reported: {targets:?}"
        );
    }

    #[test]
    fn should_skip_dir_matches_common_tooling_and_build_folders() {
        for skipped in [
            ".git",
            ".gedk",
            ".gedk-cache",
            "node_modules",
            "target",
            "dist",
        ] {
            assert!(should_skip_dir(Path::new(skipped)), "should skip {skipped}");
        }
        for kept in ["src", "fx", "shared"] {
            assert!(!should_skip_dir(Path::new(kept)), "should keep {kept}");
        }
    }
}
