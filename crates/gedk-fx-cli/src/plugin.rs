//! `gedk-fx plugin`: builds native CLAP, AU v2, LV2, and Standalone plug-ins.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::process::ExitCode;

use gedk_fx_compiler::{FsModules, NativeDspOptions};
use gedk_fx_plugin::{
    CrateGenConfig, DependencySpec, GenerationMode, PluginBuildError, PluginBuildRequest,
    PluginFormat, build_plugin, runtime_crate_dir,
};

use gedk_fx_compiler::build_map::resolve_effect_targets;
use gedk_fx_compiler::{Diagnostic, Severity};

const PLUGIN_USAGE: &str = "usage:
  gedk-fx plugin init [DIR]    write the device type declarations (gedk.d.ts) to DIR (default: .)
  gedk-fx plugin build <entry-or-folder-or-map>... [--mode <bundle|library|dynamic-abi>] [--format <clap,au,lv2,standalone,all>] [--out <dir>] [--config <name>=<value>]... [--dep-mode <path|workspace>] [--no-workspace] [--universal] [--dev-telemetry] [--cache-dir <dir>]

A device's panel is a Rust gedk view in <entry>.panel.rs beside the entry; the build
compiles it into the plug-in with a `params` module that names the device's sliders and meters.";

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
enum DepMode {
    #[default]
    Path,
    Workspace,
}

impl DepMode {
    fn parse(s: &str) -> Result<Self, String> {
        match s.trim().to_ascii_lowercase().as_str() {
            "path" => Ok(DepMode::Path),
            "workspace" => Ok(DepMode::Workspace),
            other => Err(format!(
                "unknown `--dep-mode` `{other}` (expected `path` or `workspace`)"
            )),
        }
    }
}

pub fn run(args: &[String]) -> ExitCode {
    match args.first().map(String::as_str) {
        Some("build") => run_build(&args[1..]),
        Some("init") => init(args.get(1).map_or(Path::new("."), Path::new)),
        Some("--help" | "-h") => {
            println!("{PLUGIN_USAGE}");
            ExitCode::SUCCESS
        }
        Some(other) => usage_error(&format!("unknown plugin command `{other}`")),
        None => usage_error("expected `build` or `init`"),
    }
}

/// Writes the ambient declarations that editors use to type-check device sources.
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
            eprintln!("gedk-fx plugin init: {}: {e}", path.display());
            ExitCode::FAILURE
        }
    }
}

fn usage_error(message: &str) -> ExitCode {
    eprintln!("gedk plugin: {message}\n{PLUGIN_USAGE}");
    ExitCode::from(2)
}

struct PluginBuildArgs {
    inputs: Vec<String>,
    mode: GenerationMode,
    formats: Vec<PluginFormat>,
    out: Option<PathBuf>,
    configs: Vec<(String, f64)>,
    dep_mode: DepMode,
    no_workspace: bool,
    universal: bool,
    dev_telemetry: bool,
    cache_dir: PathBuf,
}

fn parse_build_args(args: &[String]) -> Result<Option<PluginBuildArgs>, String> {
    if args.iter().any(|a| a == "--help" || a == "-h") {
        return Ok(None);
    }

    let mut inputs = Vec::new();
    let mut mode = GenerationMode::PluginBundle;
    let mut format_set = BTreeSet::new();
    let mut out: Option<PathBuf> = None;
    let mut configs = Vec::new();
    let mut dep_mode = DepMode::Path;
    let mut no_workspace = false;
    let mut universal = false;
    let mut dev_telemetry = false;
    let mut cache_dir: Option<PathBuf> = None;

    let mut it = args.iter();
    while let Some(arg) = it.next() {
        if arg == "--mode" {
            let val = it
                .next()
                .ok_or("`--mode` needs `bundle`, `library`, or `dynamic-abi`")?;
            mode = GenerationMode::parse(val)?;
        } else if let Some(val) = arg.strip_prefix("--mode=") {
            mode = GenerationMode::parse(val)?;
        } else if arg == "--format" {
            let val = it.next().ok_or(
                "`--format` needs a format list (`clap`, `au`, `lv2`, `standalone`, `all`)",
            )?;
            for f in PluginFormat::parse_list(val)? {
                format_set.insert(f);
            }
        } else if let Some(val) = arg.strip_prefix("--format=") {
            for f in PluginFormat::parse_list(val)? {
                format_set.insert(f);
            }
        } else if arg == "--out" {
            let val = it.next().ok_or("`--out` needs a folder")?;
            out = Some(PathBuf::from(val));
        } else if let Some(val) = arg.strip_prefix("--out=") {
            out = Some(PathBuf::from(val));
        } else if arg == "--config" {
            let val = it.next().ok_or("`--config` needs `<name>=<value>`")?;
            configs.push(parse_config_override(val)?);
        } else if let Some(val) = arg.strip_prefix("--config=") {
            configs.push(parse_config_override(val)?);
        } else if arg == "--dep-mode" {
            let val = it
                .next()
                .ok_or("`--dep-mode` needs `path` or `workspace`")?;
            dep_mode = DepMode::parse(val)?;
        } else if let Some(val) = arg.strip_prefix("--dep-mode=") {
            dep_mode = DepMode::parse(val)?;
        } else if arg == "--no-workspace" {
            no_workspace = true;
        } else if arg == "--universal" {
            universal = true;
        } else if arg == "--dev-telemetry" {
            dev_telemetry = true;
        } else if arg == "--cache-dir" {
            let val = it.next().ok_or("`--cache-dir` needs a folder")?;
            cache_dir = Some(PathBuf::from(val));
        } else if let Some(val) = arg.strip_prefix("--cache-dir=") {
            cache_dir = Some(PathBuf::from(val));
        } else if arg.starts_with('-') {
            return Err(format!("unknown option `{arg}`"));
        } else {
            inputs.push(arg.clone());
        }
    }

    if inputs.is_empty() {
        return Err("expected a .gedk file, a source folder, or a gedk.map file".to_string());
    }

    let formats = if format_set.is_empty() {
        vec![PluginFormat::Clap]
    } else {
        format_set.into_iter().collect()
    };

    let cache_dir = cache_dir.unwrap_or_else(default_cache_dir);
    Ok(Some(PluginBuildArgs {
        inputs,
        mode,
        formats,
        out,
        configs,
        dep_mode,
        no_workspace,
        universal,
        dev_telemetry,
        cache_dir,
    }))
}

fn default_cache_dir() -> PathBuf {
    if let Ok(env_dir) = std::env::var("GEDK_FX_CACHE_DIR")
        && !env_dir.trim().is_empty()
    {
        return PathBuf::from(env_dir).join("plugin-build");
    }
    PathBuf::from(".gedk-cache").join("plugin-build")
}

/// Cargo builds compiled plug-in and dynamic-ABI modes. Only macOS AU v2 also
/// needs CMake and a C++ compiler, for `clap-wrapper`.
fn preflight_toolchain(mode: GenerationMode, formats: &[PluginFormat]) -> Result<(), Vec<String>> {
    if mode == GenerationMode::Library {
        return Ok(());
    }
    let mut missing = Vec::new();
    let has_cargo = std::env::var_os("CARGO").is_some_and(|c| Path::new(&c).is_file())
        || find_executable_on_path("cargo").is_some();
    if !has_cargo {
        missing.push("cargo: not found on PATH (install Rust from https://rustup.rs)".to_string());
    }
    if mode == GenerationMode::PluginBundle && formats.contains(&PluginFormat::Au) {
        if find_executable_on_path("cmake").is_none() {
            missing.push(
                "cmake: not found on PATH, and AU v2 needs it for clap-wrapper (install CMake 3.20+ with `brew install cmake`)"
                    .to_string(),
            );
        }
        if !has_cpp_compiler() {
            missing.push(
                "C++ compiler: none of `c++` or `clang++` found on PATH, and AU v2 needs one for clap-wrapper (install the Xcode Command Line Tools)"
                    .to_string(),
            );
        }
    }
    if missing.is_empty() {
        Ok(())
    } else {
        Err(missing)
    }
}

fn has_cpp_compiler() -> bool {
    if let Ok(cxx) = std::env::var("CXX")
        && !cxx.trim().is_empty()
        && (Path::new(&cxx).is_file() || find_executable_on_path(&cxx).is_some())
    {
        return true;
    }
    ["c++", "clang++", "g++", "cl"]
        .iter()
        .any(|tool| find_executable_on_path(tool).is_some())
}

fn run_build(args: &[String]) -> ExitCode {
    let parsed = match parse_build_args(args) {
        Ok(Some(v)) => v,
        Ok(None) => {
            println!("{PLUGIN_USAGE}");
            return ExitCode::SUCCESS;
        }
        Err(e) => return usage_error(&e),
    };

    if let Err(missing) = preflight_toolchain(parsed.mode, &parsed.formats) {
        eprintln!("gedk-fx plugin build: missing required native build tool(s):");
        for item in missing {
            eprintln!("  - {item}");
        }
        return ExitCode::FAILURE;
    }

    let planned = match entries(&parsed.inputs, parsed.out.as_deref()) {
        Ok(p) => p,
        Err(e) => return usage_error(&e),
    };

    let dsp_options = NativeDspOptions {
        configs: parsed.configs,
        ..Default::default()
    };
    let mut crate_cfg = CrateGenConfig::for_mode(parsed.mode, runtime_crate_dir());
    if parsed.dep_mode == DepMode::Workspace {
        crate_cfg.runtime_dep = DependencySpec::Workspace;
    }
    if parsed.no_workspace {
        crate_cfg.emit_workspace_table = false;
        crate_cfg.emit_profile_tables = false;
    }

    let mut failed = false;

    for item in &planned {
        let source = FsModules::new(&item.root);
        let mut req = PluginBuildRequest::new(&item.id, &item.out_dir);
        req.mode = parsed.mode;
        req.crate_config = Some(crate_cfg.clone());
        req.formats = parsed.formats.clone();
        req.dsp_options = dsp_options.clone();
        req.universal = parsed.universal;
        req.enable_dev_telemetry = parsed.dev_telemetry;
        req.cache_dir = Some(parsed.cache_dir.clone());

        match build_plugin(&req, &source) {
            Ok(built) => {
                print_diagnostics(&source, &built.dsp.warnings);
                let entry_path = item.root.join(&item.id);
                match parsed.mode {
                    GenerationMode::PluginBundle => {
                        for (fmt, path) in &built.artifacts {
                            println!(
                                "built {} [{fmt}] -> {}",
                                entry_path.display(),
                                path.display()
                            );
                        }
                    }
                    GenerationMode::DynamicAbi => {
                        if let Some(path) = &built.dynamic_abi_library {
                            println!(
                                "built {} [dynamic-abi] -> {}",
                                entry_path.display(),
                                path.display()
                            );
                        }
                    }
                    GenerationMode::Library => {
                        println!(
                            "generated {} [{}] -> {}",
                            entry_path.display(),
                            parsed.mode,
                            built.crate_dir.display()
                        );
                    }
                }
            }
            Err(PluginBuildError::Compile(diags)) => {
                print_diagnostics(&source, &diags);
                failed = true;
            }
            Err(err) => {
                eprintln!("gedk-fx plugin build: {err}");
                failed = true;
            }
        }
    }

    if failed {
        ExitCode::FAILURE
    } else {
        ExitCode::SUCCESS
    }
}

/// One device to build: the source folder, the entry's id within it, and its output folder.
struct Entry {
    root: PathBuf,
    id: String,
    out_dir: PathBuf,
}

/// Expands folder, file, and `gedk.map` arguments into their top-level device files.
fn entries(paths: &[String], explicit_out: Option<&Path>) -> Result<Vec<Entry>, String> {
    if paths.is_empty() {
        return Err("expected a folder, a device file, or a gedk.map file".to_string());
    }
    let default_out = explicit_out.unwrap_or_else(|| Path::new("out"));
    let mut out = Vec::new();
    for p in paths {
        for target in resolve_effect_targets(Path::new(p))? {
            let out_dir = match explicit_out {
                Some(dir) => dir.to_path_buf(),
                None => target.out_dir.unwrap_or_else(|| default_out.to_path_buf()),
            };
            out.push(Entry {
                root: target.source_root,
                id: target.entry_id,
                out_dir,
            });
        }
    }
    Ok(out)
}

/// Locates an executable binary on `PATH`.
fn find_executable_on_path(name: &str) -> Option<PathBuf> {
    let path_var = std::env::var_os("PATH")?;
    for dir in std::env::split_paths(&path_var) {
        let candidate = dir.join(name);
        if candidate.is_file() {
            return Some(candidate);
        }
        #[cfg(windows)]
        {
            for ext in ["exe", "cmd", "bat"] {
                let with_ext = dir.join(format!("{name}.{ext}"));
                if with_ext.is_file() {
                    return Some(with_ext);
                }
            }
        }
    }
    None
}

fn parse_config_override(spec: &str) -> Result<(String, f64), String> {
    let Some((name, raw)) = spec.split_once('=') else {
        return Err(format!(
            "invalid `--config` value `{spec}` (expected `<name>=<value>`)"
        ));
    };
    let name = name.trim();
    if name.is_empty() {
        return Err(format!(
            "invalid `--config` value `{spec}` (missing config name)"
        ));
    }
    let val: f64 = raw
        .trim()
        .parse()
        .ok()
        .filter(|v: &f64| v.is_finite())
        .ok_or_else(|| format!("invalid `--config` number `{raw}` for `{name}`"))?;
    Ok((name.to_string(), val))
}

fn print_diagnostics(source: &FsModules, diags: &[Diagnostic]) {
    for d in diags {
        let kind = match d.severity {
            Severity::Error => "error",
            Severity::Warning => "warning",
        };
        eprintln!(
            "{}:{}:{}: {kind}: {}",
            source.path(&d.file).display(),
            d.line,
            d.column,
            d.message
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(items: &[&str]) -> Vec<String> {
        items.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn parse_build_args_defaults_to_clap_bundle() {
        let parsed = parse_build_args(&args(&["gain_panel.gedk"]))
            .unwrap()
            .unwrap();
        assert_eq!(parsed.mode, GenerationMode::PluginBundle);
        assert_eq!(parsed.formats, vec![PluginFormat::Clap]);
    }

    #[test]
    fn parse_build_args_rejects_removed_renderer_flag() {
        let err = parse_build_args(&args(&["gain_panel.gedk", "--renderer", "gpui"]))
            .err()
            .expect("removed --renderer flag must be rejected");
        assert!(err.contains("unknown option"), "{err}");
    }
}
