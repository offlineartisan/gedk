//! `gedk-fx`: checks and builds gedk effects.
//!
//! ```text
//! gedk-fx check <entry.gedk>... [--root DIR]
//! gedk-fx build <entry.gedk>... [--target jsfx|rust] [--out DIR] [--root DIR]
//! gedk-fx typecheck <folder>...
//! gedk-fx init [DIR]
//! gedk-fx plugin build <device>... [options]
//! gedk-fx plugin init [DIR]
//! gedk-fx host measure <bundle> [options]
//! gedk-fx host render <bundle> --out <file.png>
//! gedk-fx --version
//! gedk-fx --commit
//! ```
//!
//! Module ids are paths relative to `--root`, which defaults to each entry's folder.

use std::path::{Path, PathBuf};
use std::process::ExitCode;

use gedk_fx_compiler::{Diagnostic, FsModules, NativeDspOptions, Severity};

mod host;
mod plugin;
mod typecheck;

const USAGE: &str = "usage:
  gedk-fx check <entry.gedk>... [--root DIR]
  gedk-fx build <entry.gedk>... [--target jsfx|rust] [--out DIR] [--root DIR]
  gedk-fx typecheck <folder>...    type-check with tsc (GEDK_FX_TSC overrides the tsc path)
  gedk-fx init [DIR]    write the ambient type declarations to DIR (default: .)
  gedk-fx plugin build <device>...    build a device to CLAP, VST3, AU, LV2 or Standalone (see `gedk-fx plugin --help`)
  gedk-fx plugin init [DIR]    write the device type declarations to DIR (default: .)
  gedk-fx host measure <bundle>    measure CPU time per block, latency, memory and panel cost of a CLAP or VST3 (see `gedk-fx host --help`)
  gedk-fx host render <bundle> --out <file.png>    write one panel frame of a bundle built with `--dev-telemetry`
  gedk-fx --version
  gedk-fx --commit    print the full source commit, for tools that compare it with a pin";

#[derive(Clone, Copy, PartialEq, Debug)]
enum Target {
    Jsfx,
    Rust,
}

#[derive(Debug)]
struct Args {
    command: String,
    entries: Vec<PathBuf>,
    root: Option<PathBuf>,
    out: Option<PathBuf>,
    target: Target,
}

fn parse_args(raw: Vec<String>) -> Result<Args, String> {
    let mut it = raw.into_iter();
    let command = it.next().ok_or_else(|| USAGE.to_string())?;
    let mut args = Args {
        command,
        entries: Vec::new(),
        root: None,
        out: None,
        target: Target::Jsfx,
    };
    while let Some(arg) = it.next() {
        let mut value = |name: &str| it.next().ok_or_else(|| format!("{name} needs a value"));
        match arg.as_str() {
            "--root" => args.root = Some(PathBuf::from(value("--root")?)),
            "--out" | "-o" => args.out = Some(PathBuf::from(value("--out")?)),
            "--target" => {
                args.target = match value("--target")?.as_str() {
                    "jsfx" => Target::Jsfx,
                    "rust" => Target::Rust,
                    other => return Err(format!("unknown target `{other}`; use jsfx or rust")),
                }
            }
            flag if flag.starts_with('-') => return Err(format!("unknown option `{flag}`")),
            entry => args.entries.push(PathBuf::from(entry)),
        }
    }
    if args.entries.is_empty() {
        return Err(format!(
            "`{}` needs at least one entry file\n{USAGE}",
            args.command
        ));
    }
    Ok(args)
}

/// Splits an entry path into the module root and the entry's module id under it.
fn locate(entry: &Path, root: Option<&Path>) -> Result<(PathBuf, String), String> {
    let entry = entry
        .canonicalize()
        .map_err(|e| format!("{}: {e}", entry.display()))?;
    let root = match root {
        Some(r) => r
            .canonicalize()
            .map_err(|e| format!("{}: {e}", r.display()))?,
        None => entry.parent().map(Path::to_path_buf).unwrap_or_default(),
    };
    let id = entry
        .strip_prefix(&root)
        .map_err(|_| format!("{} is not under --root {}", entry.display(), root.display()))?
        .to_string_lossy()
        .replace('\\', "/");
    Ok((root, id))
}

fn report(diags: &[Diagnostic]) -> bool {
    let mut failed = false;
    for d in diags {
        eprintln!("{d}");
        failed |= d.severity == Severity::Error;
    }
    failed
}

fn output_path(out: Option<&Path>, root: &Path, id: &str, ext: &str) -> PathBuf {
    let rel = Path::new(id).with_extension(ext);
    match out {
        Some(dir) => dir.join(rel),
        None => root.join(rel),
    }
}

fn run_one(args: &Args, entry: &Path) -> Result<bool, String> {
    let (root, id) = locate(entry, args.root.as_deref())?;
    let modules = FsModules::new(&root);
    let checked = match gedk_fx_compiler::check_program(&id, &modules) {
        Ok(checked) => checked,
        Err(diags) => {
            report(&diags);
            return Ok(false);
        }
    };
    if args.command == "check" {
        return Ok(!report(checked.warnings()));
    }
    let (text, warnings, ext) = match args.target {
        Target::Jsfx => match checked.emit_jsfx() {
            Ok(c) => (c.jsfx, c.warnings, "jsfx"),
            Err(diags) => {
                report(&diags);
                return Ok(false);
            }
        },
        Target::Rust => match checked.emit_native_dsp(&NativeDspOptions::default()) {
            Ok(c) => (c.rust, c.warnings, "rs"),
            Err(diags) => {
                report(&diags);
                return Ok(false);
            }
        },
    };
    if report(&warnings) {
        return Ok(false);
    }
    let path = output_path(args.out.as_deref(), &root, &id, ext);
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(|e| format!("{}: {e}", parent.display()))?;
    }
    std::fs::write(&path, text).map_err(|e| format!("{}: {e}", path.display()))?;
    println!("wrote {}", path.display());
    Ok(true)
}

/// Writes the ambient TypeScript declarations that editors use to type-check `.gedk` sources.
fn init(dir: &Path) -> ExitCode {
    let path = dir.join(gedk_fx_compiler::DECLARATIONS_FILE_NAME);
    match std::fs::create_dir_all(dir)
        .and_then(|()| std::fs::write(&path, gedk_fx_compiler::DECLARATIONS))
    {
        Ok(()) => {
            println!("wrote {}", path.display());
            ExitCode::SUCCESS
        }
        Err(e) => {
            eprintln!("error: {}: {e}", path.display());
            ExitCode::FAILURE
        }
    }
}

fn main() -> ExitCode {
    let raw: Vec<String> = std::env::args().skip(1).collect();
    if raw.first().is_some_and(|a| a == "--commit") {
        println!("commit: {}", env!("GEDK_FX_GIT_COMMIT"));
        return ExitCode::SUCCESS;
    }
    if raw.first().is_some_and(|a| a == "--version" || a == "-V") {
        println!("gedk-fx {} ({})", gedk_fx_compiler::VERSION, env!("GEDK_FX_GIT_REV"));
        return ExitCode::SUCCESS;
    }
    if raw.first().is_some_and(|a| a == "--help" || a == "-h") {
        println!("{USAGE}");
        return ExitCode::SUCCESS;
    }
    if raw.first().is_some_and(|a| a == "typecheck") {
        return typecheck::run(&raw[1..]);
    }
    if raw.first().is_some_and(|a| a == "plugin") {
        return plugin::run(&raw[1..]);
    }
    if raw.first().is_some_and(|a| a == "host") {
        return host::run(&raw[1..]);
    }
    if raw.first().is_some_and(|a| a == "init") {
        return init(raw.get(1).map_or(Path::new("."), Path::new));
    }
    let args = match parse_args(raw) {
        Ok(a) if a.command == "check" || a.command == "build" => a,
        Ok(a) => {
            eprintln!("unknown command `{}`\n{USAGE}", a.command);
            return ExitCode::from(2);
        }
        Err(e) => {
            eprintln!("{e}");
            return ExitCode::from(2);
        }
    };
    let mut ok = true;
    for entry in &args.entries {
        match run_one(&args, entry) {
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
