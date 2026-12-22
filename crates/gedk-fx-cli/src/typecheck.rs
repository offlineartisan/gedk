//! `gedk-fx typecheck`: type-checks `.gedk` sources with the TypeScript compiler.
//!
//! Each folder is copied to a temporary staging folder. Each `.gedk` file becomes a `.tsx` file,
//! and relative `.gedk` import specifiers become `.tsx`. The staging folder also gets `gedk.d.ts`
//! and a `tsconfig.json`. Then `tsc --noEmit` runs, and diagnostics point back at the `.gedk`
//! files. `tsc` is `$GEDK_FX_TSC`, else `node_modules/.bin/tsc` in or above the current folder or a
//! checked folder, else `tsc` on `PATH`.

use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode};

const TSCONFIG: &str = r#"{
  "compilerOptions": {
    "target": "ES2020",
    "module": "ESNext",
    "moduleResolution": "Bundler",
    "jsx": "preserve",
    "strict": true,
    "noEmit": true,
    "noLib": true,
    "allowImportingTsExtensions": true,
    "types": []
  },
  "include": ["**/*.ts", "**/*.tsx"]
}
"#;

pub fn run(args: &[String]) -> ExitCode {
    if args.is_empty() {
        eprintln!("usage: gedk-fx typecheck <folder>...");
        return ExitCode::from(2);
    }
    let mut ok = true;
    for folder in args {
        match check_folder(Path::new(folder)) {
            Ok(passed) => ok &= passed,
            Err(e) => {
                eprintln!("error: {e}");
                ok = false;
            }
        }
    }
    if ok {
        ExitCode::SUCCESS
    } else {
        ExitCode::FAILURE
    }
}

fn check_folder(folder: &Path) -> Result<bool, String> {
    let root = folder
        .canonicalize()
        .map_err(|e| format!("{}: {e}", folder.display()))?;
    if !root.is_dir() {
        return Err(format!("{} is not a folder", folder.display()));
    }
    let tsc = locate_tsc(&root)?;
    let stage = tempfile::tempdir().map_err(|e| format!("cannot create staging folder: {e}"))?;
    let mut staged = 0usize;
    stage_tree(&root, &root, stage.path(), &mut staged)?;
    if staged == 0 {
        println!("{}: no .gedk files", folder.display());
        return Ok(true);
    }
    write(
        &stage.path().join(gedk_fx_compiler::DECLARATIONS_FILE_NAME),
        gedk_fx_compiler::DECLARATIONS,
    )?;
    write(&stage.path().join("tsconfig.json"), TSCONFIG)?;

    let output = Command::new(&tsc)
        .arg("--noEmit")
        .arg("--pretty")
        .arg("false")
        .arg("-p")
        .arg("tsconfig.json")
        .current_dir(stage.path())
        .output()
        .map_err(|e| format!("cannot run `{}`: {e}", tsc.display()))?;
    let text = format!(
        "{}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    for line in text.lines().filter(|l| !l.is_empty()) {
        eprintln!("{}", remap_line(line, folder));
    }
    Ok(output.status.success())
}

fn write(path: &Path, text: &str) -> Result<(), String> {
    std::fs::write(path, text).map_err(|e| format!("cannot write {}: {e}", path.display()))
}

fn stage_tree(root: &Path, dir: &Path, stage: &Path, staged: &mut usize) -> Result<(), String> {
    let entries = std::fs::read_dir(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    for entry in entries {
        let path = entry.map_err(|e| format!("{}: {e}", dir.display()))?.path();
        let name = path
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default();
        if name.starts_with('.') || name == "node_modules" || name == "target" {
            continue;
        }
        let rel = path.strip_prefix(root).unwrap_or(&path);
        if path.is_dir() {
            stage_tree(root, &path, stage, staged)?;
        } else if path.extension().is_some_and(|e| e == "gedk") {
            let text =
                std::fs::read_to_string(&path).map_err(|e| format!("{}: {e}", path.display()))?;
            let dest = stage.join(rel).with_extension("tsx");
            if let Some(parent) = dest.parent() {
                std::fs::create_dir_all(parent)
                    .map_err(|e| format!("{}: {e}", parent.display()))?;
            }
            write(&dest, &rewrite_specifiers(&text))?;
            *staged += 1;
        }
    }
    Ok(())
}

/// Rewrites relative module specifiers that end in `.gedk` (in `from "..."`, `import "..."` and
/// `import("...")`) to end in `.tsx`.
pub(crate) fn rewrite_specifiers(source: &str) -> String {
    let mut out = String::with_capacity(source.len());
    let mut rest = source;
    while let Some(pos) = rest.find(".gedk") {
        let (before, after) = rest.split_at(pos);
        let after = &after[".gedk".len()..];
        let quote = after.chars().next();
        let opens = match quote {
            Some(q @ ('"' | '\'')) => before.rfind(q).map(|i| (i, q)),
            _ => None,
        };
        let is_relative = opens.is_some_and(|(i, _)| {
            let spec = &before[i + 1..];
            !spec.contains('\n') && (spec.starts_with("./") || spec.starts_with("../"))
        });
        let is_module = opens.is_some_and(|(i, _)| {
            let lead = before[..i].trim_end();
            lead.ends_with("from") || lead.ends_with("import") || lead.ends_with("import(")
        });
        out.push_str(before);
        out.push_str(if is_relative && is_module {
            ".tsx"
        } else {
            ".gedk"
        });
        rest = after;
    }
    out.push_str(rest);
    out
}

/// Maps `path/file.tsx(line,col)` in a `tsc` line back to `folder/path/file.gedk(line,col)`.
fn remap_line(line: &str, folder: &Path) -> String {
    match line.find(".tsx(") {
        Some(i) if !line[..i].contains(' ') => {
            let rel = &line[..i];
            let shown = folder.join(format!("{rel}.gedk"));
            let tail = line[i + ".tsx".len()..].replace(".tsx'", ".gedk'");
            format!("{}{tail}", shown.display())
        }
        _ => line.to_string(),
    }
}

fn locate_tsc(root: &Path) -> Result<PathBuf, String> {
    if let Some(explicit) = std::env::var_os("GEDK_FX_TSC") {
        let path = PathBuf::from(explicit);
        return if path.is_file() {
            Ok(path)
        } else {
            Err(format!("GEDK_FX_TSC={} is not a file", path.display()))
        };
    }
    let cwd = std::env::current_dir().ok();
    for start in cwd.iter().map(PathBuf::as_path).chain([root]) {
        for dir in start.ancestors() {
            let candidate = dir.join("node_modules/.bin/tsc");
            if candidate.is_file() {
                return Ok(candidate);
            }
        }
    }
    if let Some(paths) = std::env::var_os("PATH") {
        for dir in std::env::split_paths(&paths) {
            let candidate = dir.join("tsc");
            if candidate.is_file() {
                return Ok(candidate);
            }
        }
    }
    Err(
        "cannot find `tsc`. Install TypeScript (`npm install -D typescript`) or set GEDK_FX_TSC"
            .into(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rewrites_only_relative_module_specifiers() {
        let src = r#"import { a } from "./dsp/atan.gedk";
export * from '../utils/random.gedk';
import "./side.gedk";
import { s } from "gedk/std";
const note = "see ./notes.gedk";
"#;
        let out = rewrite_specifiers(src);
        assert!(out.contains(r#"from "./dsp/atan.tsx""#));
        assert!(out.contains("from '../utils/random.tsx'"));
        assert!(out.contains(r#"import "./side.tsx""#));
        assert!(out.contains(r#"from "gedk/std""#));
        assert!(out.contains(r#""see ./notes.gedk""#));
    }

    #[test]
    fn remaps_tsc_paths() {
        let line = "dsp/atan.tsx(3,5): error TS2322: bad";
        assert_eq!(
            remap_line(line, Path::new("src")),
            "src/dsp/atan.gedk(3,5): error TS2322: bad"
        );
        assert_eq!(
            remap_line(
                "a.tsx(1,2): error TS2307: Cannot find module './b.tsx'",
                Path::new(".")
            ),
            "./a.gedk(1,2): error TS2307: Cannot find module './b.gedk'"
        );
        assert_eq!(
            remap_line("Found 1 error.", Path::new("src")),
            "Found 1 error."
        );
    }
}
