//! Native audio plug-in and embeddable crate packaging for gedk effects.
//!
//! Compiles each effect directly to pure-Rust DSP (`pub struct Dsp`) with an
//! optional Rust `gedk` panel (`<entry>.panel.rs`), then generates a Cargo crate
//! targeting plug-in bundles (CLAP, LV2, Standalone, macOS AU v2), an
//! embeddable Rust library, or a lightweight dynamic-ABI `cdylib`.

mod au;
mod deps;
pub mod generate;
pub mod identity;
pub mod lv2;

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use gedk_fx_compiler::{
    CompiledNativeDsp, Diagnostic, ModuleSource, NativeDspOptions, check_program,
};

pub use generate::{CrateGenConfig, CrateSources, DependencySpec, GenerationMode};
pub use identity::{
    EffectIdentityInput, PluginIdentity, PluginIdentityOverrides, derive_plugin_identity, slugify,
};
pub use lv2::{
    lv2_binary_filename, render_lv2_manifest_ttl, render_lv2_plugin_ttl,
    render_lv2_plugin_ttl_with_options, render_lv2_plugin_ttl_with_state,
};

/// Minimum macOS version shared by generated builds, AU CMake wrappers, and bundle plists.
pub const MACOS_DEPLOYMENT_TARGET: &str = "11.0";

/// Native plug-in bundle formats supported by the packaging pipeline.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum PluginFormat {
    Clap,
    Au,
    Lv2,
    Standalone,
}

impl PluginFormat {
    /// Parses a single format name (`clap`, `au`, `lv2`, `standalone`).
    pub fn parse(s: &str) -> Result<Self, String> {
        match s.trim().to_ascii_lowercase().as_str() {
            "clap" => Ok(PluginFormat::Clap),
            "au" | "auv2" => Ok(PluginFormat::Au),
            "lv2" => Ok(PluginFormat::Lv2),
            "standalone" => Ok(PluginFormat::Standalone),
            other => Err(format!(
                "unknown format `{other}` (expected `clap`, `au`, `lv2`, `standalone`, or `all`)"
            )),
        }
    }

    /// Parses a comma-separated format list (including `all`).
    pub fn parse_list(spec: &str) -> Result<Vec<Self>, String> {
        let mut set = BTreeSet::new();
        for part in spec.split(',') {
            let trimmed = part.trim();
            if trimmed.is_empty() {
                continue;
            }
            if trimmed.eq_ignore_ascii_case("all") {
                for fmt in Self::all_for_host() {
                    set.insert(fmt);
                }
            } else {
                set.insert(Self::parse(trimmed)?);
            }
        }
        if set.is_empty() {
            return Err("`--format` requires at least one format".to_string());
        }
        Ok(set.into_iter().collect())
    }

    /// Returns all formats supported on the current host OS.
    pub fn all_for_host() -> Vec<Self> {
        let mut list = vec![PluginFormat::Clap];
        if cfg!(target_os = "macos") {
            list.push(PluginFormat::Au);
        }
        list.push(PluginFormat::Lv2);
        list.push(PluginFormat::Standalone);
        list
    }

    pub fn as_str(&self) -> &'static str {
        match self {
            PluginFormat::Clap => "clap",
            PluginFormat::Au => "au",
            PluginFormat::Lv2 => "lv2",
            PluginFormat::Standalone => "standalone",
        }
    }
}

impl fmt::Display for PluginFormat {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Request describing a native plug-in build from a gedk entry module.
#[derive(Debug, Clone)]
pub struct PluginBuildRequest {
    /// Entry module id inside `ModuleSource`, such as `stereo_lowpass.gedk`.
    pub entry: String,
    /// Directory where built plug-in bundles are placed.
    pub output_dir: PathBuf,
    /// Optional working directory for the generated crate. Defaults to `<cache_dir>/effects/<slug>`
    /// when `cache_dir` is set, or `<output_dir>/.gedk-build/<slug>`.
    pub build_dir: Option<PathBuf>,
    /// Optional persistent cache root. It holds the AU SDK sources for CMake (`<cache_dir>/deps`),
    /// the shared Cargo target directory (`<cache_dir>/cargo-target`), and per-effect build directories.
    pub cache_dir: Option<PathBuf>,
    /// Target formats to build when `mode == GenerationMode::PluginBundle`.
    /// Defaults to `[PluginFormat::Clap]`.
    pub formats: Vec<PluginFormat>,
    /// Packaging mode (plug-in bundles, embeddable library, or dynamic ABI).
    pub mode: GenerationMode,
    /// Optional crate generation overrides (dependency specs, `[workspace]`, `[profile]`).
    pub crate_config: Option<CrateGenConfig>,
    /// Options passed to `CheckedProgram::emit_native_dsp`.
    pub dsp_options: NativeDspOptions,
    /// Optional explicit overrides for plug-in identity metadata.
    pub identity_overrides: PluginIdentityOverrides,
    /// Build configuration (`true` for Release, `false` for Debug).
    pub release: bool,
    /// On macOS, build a universal (`arm64;x86_64`) binary when true.
    pub universal: bool,
    /// Test-only flag. It adds `gedk_fx_inspector_*` C exports and an audio-thread allocation
    /// counter. These replace the old `"gedk.probe-inspector/1"` CLAP extension.
    pub enable_test_inspector: bool,
    /// Dev-host flag. Exports the opt-in `gedk_fx_dev_telemetry_*` C ABI for live
    /// meter probes, display buffers, slider mappings, and offscreen RGBA8 frames.
    /// Production `gedk-fx plugin build` artifacts leave this false.
    pub enable_dev_telemetry: bool,
}

impl PluginBuildRequest {
    pub fn new(entry: impl Into<String>, output_dir: impl Into<PathBuf>) -> Self {
        Self {
            entry: entry.into(),
            output_dir: output_dir.into(),
            build_dir: None,
            cache_dir: None,
            formats: vec![PluginFormat::Clap],
            mode: GenerationMode::PluginBundle,
            crate_config: None,
            dsp_options: NativeDspOptions::default(),
            identity_overrides: PluginIdentityOverrides::default(),
            release: true,
            universal: false,
            enable_test_inspector: false,
            enable_dev_telemetry: false,
        }
    }
}

/// Output of a successful native plug-in or crate build.
#[derive(Debug, Clone)]
pub struct PluginBuildResult {
    pub identity: PluginIdentity,
    /// Path to the built `.clap` bundle when CLAP was requested (empty otherwise).
    pub clap_bundle: PathBuf,
    /// Map of every built format to its final bundle or executable path.
    pub artifacts: BTreeMap<PluginFormat, PathBuf>,
    /// Compiled pure-Rust DSP metadata and source.
    pub dsp: CompiledNativeDsp,
    /// Directory holding the generated effect crate (`Cargo.toml` and `src/`).
    pub crate_dir: PathBuf,
    /// Path to the built dynamic-ABI shared library when `mode == GenerationMode::DynamicAbi`.
    pub dynamic_abi_library: Option<PathBuf>,
    /// Directory holding the build workspace and staged binaries.
    pub build_dir: PathBuf,
}

impl PluginBuildResult {
    /// Returns the built artifact path for `format`, if it was built.
    pub fn artifact(&self, format: PluginFormat) -> Option<&Path> {
        self.artifacts.get(&format).map(PathBuf::as_path)
    }

    /// Returns the loadable dynamic library path inside `clap_bundle`.
    pub fn clap_binary_path(&self) -> PathBuf {
        if cfg!(target_os = "macos") {
            self.clap_bundle
                .join("Contents")
                .join("MacOS")
                .join(&self.identity.slug)
        } else {
            self.clap_bundle.clone()
        }
    }

    /// Returns the loadable dynamic library path inside the built `.lv2` bundle.
    pub fn lv2_binary_path(&self) -> Option<PathBuf> {
        let bundle = self.artifact(PluginFormat::Lv2)?;
        Some(bundle.join(lv2_binary_filename(&self.identity.slug)))
    }

    /// Returns the loadable dynamic library path inside the built `.component` AU bundle.
    pub fn au_binary_path(&self) -> Option<PathBuf> {
        let bundle = self.artifact(PluginFormat::Au)?;
        Some(
            bundle
                .join("Contents")
                .join("MacOS")
                .join(&self.identity.slug),
        )
    }

    /// Returns the executable binary path for the built standalone target.
    pub fn standalone_binary_path(&self) -> Option<PathBuf> {
        let artifact = self.artifact(PluginFormat::Standalone)?;
        if cfg!(target_os = "macos") {
            Some(
                artifact
                    .join("Contents")
                    .join("MacOS")
                    .join(&self.identity.slug),
            )
        } else {
            Some(artifact.to_path_buf())
        }
    }
}

/// Errors returned while compiling or packaging a native plug-in.
#[derive(Debug)]
pub enum PluginBuildError {
    Compile(Vec<Diagnostic>),
    Identity(String),
    Io(String),
    Tool(String),
}

impl fmt::Display for PluginBuildError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            PluginBuildError::Compile(diags) => {
                for (i, d) in diags.iter().enumerate() {
                    if i > 0 {
                        writeln!(f)?;
                    }
                    write!(f, "{d}")?;
                }
                Ok(())
            }
            PluginBuildError::Identity(msg)
            | PluginBuildError::Io(msg)
            | PluginBuildError::Tool(msg) => f.write_str(msg),
        }
    }
}

impl std::error::Error for PluginBuildError {}

/// Path to the `gedk-fx-plugin-runtime` crate that generated effect crates link.
pub fn runtime_crate_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../gedk-fx-plugin-runtime")
}

/// Compiles a gedk entry module to pure-Rust DSP (plus an optional Rust `gedk` panel
/// `<entry>.panel.rs`) and builds a loadable native `.clap` plug-in bundle with Cargo.
pub fn build_clap_plugin(
    request: &PluginBuildRequest,
    modules: &dyn ModuleSource,
) -> Result<PluginBuildResult, PluginBuildError> {
    let mut clap_req = request.clone();
    clap_req.mode = GenerationMode::PluginBundle;
    clap_req.formats = vec![PluginFormat::Clap];
    build_plugin(&clap_req, modules)
}

pub use gedk_fx_plugin_runtime::link::{latency_from_pdc, tail_from_ext};

/// AU v2 component type for an effect:
/// - `"aumi"` for zero-output MIDI processors,
/// - `"aumu"` for zero-input MIDI instruments,
/// - `"aumf"` for MIDI-controlled audio effects,
/// - `"aufx"` for audio effects.
pub fn au_type(dsp: &CompiledNativeDsp) -> &'static str {
    let has_midi = dsp.has_midi_in || dsp.has_midi_out;
    if dsp.meta.num_outputs == 0 && has_midi {
        "aumi"
    } else if dsp.meta.num_inputs == 0 && dsp.has_midi_in {
        "aumu"
    } else if has_midi {
        "aumf"
    } else {
        "aufx"
    }
}

fn write_crate_sources(crate_dir: &Path, sources: &CrateSources) -> Result<(), PluginBuildError> {
    let src_dir = crate_dir.join("src");
    create_dir(&src_dir)?;
    write_if_changed(&crate_dir.join("Cargo.toml"), &sources.cargo_toml)?;
    write_if_changed(&src_dir.join("lib.rs"), &sources.lib_rs)?;
    match &sources.main_rs {
        Some(main) => write_if_changed(&src_dir.join("main.rs"), main)?,
        None => {
            let _ = fs::remove_file(src_dir.join("main.rs"));
        }
    }
    match &sources.dsp_rs {
        Some(dsp) => write_if_changed(&src_dir.join("dsp.rs"), dsp)?,
        None => {
            let _ = fs::remove_file(src_dir.join("dsp.rs"));
        }
    }
    match &sources.panel_rs {
        Some(panel) => write_if_changed(&src_dir.join("panel.rs"), panel)?,
        None => {
            let _ = fs::remove_file(src_dir.join("panel.rs"));
        }
    }
    Ok(())
}

/// Stack size for the compiler worker thread.
///
/// Windows main threads start with a 1 MiB stack, which unoptimized builds
/// exhaust when lowering or emitting panels with nested conditionals.
const COMPILER_THREAD_STACK_BYTES: usize = 32 * 1024 * 1024;

enum ModuleRequest {
    Load(String),
    RepositoryPath,
}

enum ModuleResponse {
    Loaded(Option<String>),
    RepositoryPath(Option<Vec<String>>),
}

/// Forwards [`ModuleSource`] calls from the compiler worker thread back to the
/// caller thread, so non-`Sync` implementations keep working without `unsafe`.
struct ChannelModuleSource {
    req_tx: std::sync::mpsc::SyncSender<ModuleRequest>,
    resp_rx: std::sync::mpsc::Receiver<ModuleResponse>,
}

impl ModuleSource for ChannelModuleSource {
    fn load(&self, id: &str) -> Option<String> {
        self.req_tx.send(ModuleRequest::Load(id.to_string())).ok()?;
        match self.resp_rx.recv().ok()? {
            ModuleResponse::Loaded(text) => text,
            ModuleResponse::RepositoryPath(_) => None,
        }
    }

    fn repository_path(&self) -> Option<Vec<String>> {
        self.req_tx.send(ModuleRequest::RepositoryPath).ok()?;
        match self.resp_rx.recv().ok()? {
            ModuleResponse::RepositoryPath(path) => path,
            ModuleResponse::Loaded(_) => None,
        }
    }
}

fn compile_on_worker_stack(
    entry: &str,
    dsp_options: &NativeDspOptions,
    has_rust_panel: bool,
    modules: &dyn ModuleSource,
) -> Result<CompiledNativeDsp, PluginBuildError> {
    let (req_tx, req_rx) = std::sync::mpsc::sync_channel::<ModuleRequest>(0);
    let (resp_tx, resp_rx) = std::sync::mpsc::sync_channel::<ModuleResponse>(0);

    let entry = entry.to_string();
    let dsp_options = dsp_options.clone();
    let proxy = ChannelModuleSource { req_tx, resp_rx };

    let worker = std::thread::Builder::new()
        .name("gedk-fx-plugin-compiler".to_string())
        .stack_size(COMPILER_THREAD_STACK_BYTES)
        .spawn(move || {
            let checked = check_program(&entry, &proxy).map_err(PluginBuildError::Compile)?;
            // Release the request channel once loading completes so the caller
            // stops serving module reads and waits on `worker.join()`.
            drop(proxy);
            let dsp = checked
                .emit_native_dsp(&dsp_options)
                .map_err(PluginBuildError::Compile)?;
            if has_rust_panel && checked.has_gfx() {
                return Err(PluginBuildError::Tool(format!(
                    "`{entry}` has both a `gfx()` section and a Rust panel (`{}`); \
                     remove `gfx()`, whose JSX panels are deprecated",
                    rust_panel_id(&entry)
                )));
            }
            Ok(dsp)
        })
        .map_err(|e| {
            PluginBuildError::Io(format!("failed to spawn compiler worker thread: {e}"))
        })?;

    while let Ok(req) = req_rx.recv() {
        let resp = match req {
            ModuleRequest::Load(id) => ModuleResponse::Loaded(modules.load(&id)),
            ModuleRequest::RepositoryPath => {
                ModuleResponse::RepositoryPath(modules.repository_path())
            }
        };
        if resp_tx.send(resp).is_err() {
            break;
        }
    }

    match worker.join() {
        Ok(result) => result,
        Err(payload) => std::panic::resume_unwind(payload),
    }
}

/// Compiles a gedk entry module and packages it according to `request.mode`.
pub fn build_plugin(
    request: &PluginBuildRequest,
    modules: &dyn ModuleSource,
) -> Result<PluginBuildResult, PluginBuildError> {
    let mode = request
        .crate_config
        .as_ref()
        .map(|c| c.mode)
        .unwrap_or(request.mode);

    let formats: BTreeSet<PluginFormat> = if mode != GenerationMode::PluginBundle {
        BTreeSet::new()
    } else if request.formats.is_empty() {
        [PluginFormat::Clap].into_iter().collect()
    } else {
        request.formats.iter().copied().collect()
    };
    if formats.contains(&PluginFormat::Au) && !cfg!(target_os = "macos") {
        return Err(PluginBuildError::Tool(
            "AU v2 (.component) format is only supported on macOS".to_string(),
        ));
    }

    let rust_panel = modules.load(&rust_panel_id(&request.entry));
    let dsp = compile_on_worker_stack(
        &request.entry,
        &request.dsp_options,
        rust_panel.is_some(),
        modules,
    )?;

    let entry_stem = entry_stem_from_id(&request.entry);
    let id_input = EffectIdentityInput::from_native_meta(entry_stem, &dsp.meta);
    let identity = derive_plugin_identity(&id_input, &request.identity_overrides)
        .map_err(PluginBuildError::Identity)?;
    if formats.contains(&PluginFormat::Lv2) {
        lv2::check_lv2_uri(&identity.lv2_uri).map_err(PluginBuildError::Identity)?;
    }

    let crate_config = request
        .crate_config
        .clone()
        .unwrap_or_else(|| CrateGenConfig::for_mode(mode, runtime_crate_dir()));

    // Library mode emits a clean embeddable crate directly into `<output_dir>/<slug>`.
    if mode == GenerationMode::Library {
        let crate_dir = request
            .build_dir
            .clone()
            .unwrap_or_else(|| request.output_dir.join(&identity.slug));
        create_dir(&crate_dir)?;
        let sources =
            generate::generate_crate_with_panel(&identity, &dsp, rust_panel.as_deref(), &crate_config);
        write_crate_sources(&crate_dir, &sources)?;
        return Ok(PluginBuildResult {
            identity,
            clap_bundle: PathBuf::new(),
            artifacts: BTreeMap::new(),
            dsp,
            crate_dir: crate_dir.clone(),
            dynamic_abi_library: None,
            build_dir: crate_dir,
        });
    }

    let mode_suffix = match mode {
        GenerationMode::DynamicAbi => "-abi",
        _ => "",
    };
    let build_variant = if request.universal {
        format!("{}{mode_suffix}-universal", identity.slug)
    } else {
        format!("{}{mode_suffix}", identity.slug)
    };
    let build_dir =
        absolutize_path(
            &request
                .build_dir
                .clone()
                .unwrap_or_else(|| match &request.cache_dir {
                    Some(cache) => cache.join("effects").join(&build_variant),
                    None => request.output_dir.join(".gedk-build").join(&build_variant),
                }),
        )?;
    let target_dir = absolutize_path(&match &request.cache_dir {
        Some(cache) => cache.join("cargo-target"),
        None => request.output_dir.join(".gedk-build").join("cargo-target"),
    })?;
    create_dir(&build_dir)?;
    create_dir(&target_dir)?;
    create_dir(&request.output_dir)?;
    let _build_lock = deps::acquire_dir_lock_with_stale_age(
        &build_dir.join(".gedk-build.lock"),
        std::time::Duration::from_secs(7200),
        std::time::Duration::from_secs(7200),
    )?;

    // 1. Generate the effect crate.
    let crate_dir = build_dir.join("crate");
    let sources = generate::generate_crate_with_panel(
        &identity,
        &dsp,
        rust_panel.as_deref(),
        &crate_config,
    );
    write_crate_sources(&crate_dir, &sources)?;
    let lock = crate_dir.join("Cargo.lock");
    if !lock.exists() {
        let workspace_lock = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../Cargo.lock");
        if workspace_lock.is_file() {
            copy_artifact(&workspace_lock, &lock)?;
        }
    }

    let lib = generate::lib_name(&identity);
    let stage = build_dir.join("stage");
    create_dir(&stage)?;
    let triples: Vec<Option<&str>> = if request.universal && cfg!(target_os = "macos") {
        vec![Some("aarch64-apple-darwin"), Some("x86_64-apple-darwin")]
    } else {
        vec![None]
    };

    let macos_min_os = MACOS_DEPLOYMENT_TARGET;

    // DynamicAbi mode builds a single lean cdylib exporting `gedk_fx_device_entry_v1`.
    if mode == GenerationMode::DynamicAbi {
        let staged_abi = stage.join(dylib_file_name(&lib));
        {
            let _target_lock = deps::acquire_dir_lock_with_stale_age(
                &target_dir.join(".gedk-cargo.lock"),
                std::time::Duration::from_secs(7200),
                std::time::Duration::from_secs(7200),
            )?;
            let mut libs = Vec::new();
            for triple in &triples {
                let out = cargo_build(
                    &crate_dir,
                    &target_dir,
                    CargoOptions {
                        release: request.release,
                        no_default_features: true,
                        base_features: &[],
                        inspector: false,
                        dev_telemetry: false,
                        lib: true,
                        bin: None,
                        triple: *triple,
                        macos_deployment_target: macos_min_os,
                    },
                )?;
                libs.push(out.join(dylib_file_name(&lib)));
            }
            stage_binary(&libs, &staged_abi)?;
        }
        let dst = request.output_dir.join(dylib_file_name(&identity.slug));
        copy_artifact(&staged_abi, &dst)?;
        codesign_macos_if_applicable(&dst)?;
        return Ok(PluginBuildResult {
            identity,
            clap_bundle: PathBuf::new(),
            artifacts: BTreeMap::new(),
            dsp,
            crate_dir,
            dynamic_abi_library: Some(dst),
            build_dir,
        });
    }

    // 2. Build plug-in bundle targets with Cargo, then stage the binaries.
    let need_bin = formats.contains(&PluginFormat::Standalone);
    let need_lib = formats
        .iter()
        .any(|f| !matches!(f, PluginFormat::Standalone));
    let bin = generate::bin_name(&identity);
    let staged_lib = stage.join(dylib_file_name(&lib));
    let staged_bin = stage.join(exe_file_name(&bin));
    {
        // Effects sharing a target directory overwrite each other's outputs,
        // so hold its lock from `cargo build` until the binaries are staged.
        let _target_lock = deps::acquire_dir_lock_with_stale_age(
            &target_dir.join(".gedk-cargo.lock"),
            std::time::Duration::from_secs(7200),
            std::time::Duration::from_secs(7200),
        )?;
        // Keep `standalone-io` (cpal/midir/gedk-fx-audio) out of plug-in dylibs.
        let passes: [(bool, &[&str], bool, bool, &PathBuf); 2] = [
            (need_lib, &["clap", "lv2"], true, false, &staged_lib),
            (need_bin, &["standalone"], false, true, &staged_bin),
        ];
        for (wanted, base_features, lib_pass, bin_pass, staged) in passes {
            if !wanted {
                continue;
            }
            let mut libs = Vec::new();
            let mut bins = Vec::new();
            for triple in &triples {
                let out = cargo_build(
                    &crate_dir,
                    &target_dir,
                    CargoOptions {
                        release: request.release,
                        no_default_features: true,
                        base_features,
                        inspector: request.enable_test_inspector,
                        dev_telemetry: request.enable_dev_telemetry,
                        lib: lib_pass,
                        bin: bin_pass.then_some(bin.as_str()),
                        triple: *triple,
                        macos_deployment_target: macos_min_os,
                    },
                )?;
                libs.push(out.join(dylib_file_name(&lib)));
                bins.push(out.join(exe_file_name(&bin)));
            }
            if lib_pass {
                stage_binary(&libs, staged)?;
            }
            if bin_pass {
                stage_binary(&bins, &staged_bin)?;
            }
        }
    }

    // 3. Assemble bundles.
    let mut artifacts = BTreeMap::new();
    let mut clap_bundle = PathBuf::new();
    let out = &request.output_dir;
    if formats.contains(&PluginFormat::Clap) || formats.contains(&PluginFormat::Au) {
        // AU v2 embeds the CLAP bundle, so build one in `stage` when only AU was asked for.
        let clap_dir = if formats.contains(&PluginFormat::Clap) {
            out.as_path()
        } else {
            stage.as_path()
        };
        let bundle = assemble_clap(&identity, &staged_lib, clap_dir, macos_min_os)?;
        if formats.contains(&PluginFormat::Clap) {
            clap_bundle = bundle.clone();
            artifacts.insert(PluginFormat::Clap, bundle.clone());
        }
        if formats.contains(&PluginFormat::Au) {
            let deps_dir = absolutize_path(
                &request
                    .cache_dir
                    .as_ref()
                    .map(|c| c.join("deps"))
                    .unwrap_or_else(|| out.join(".gedk-build").join("deps")),
            )?;
            let abs_bundle = absolutize_path(&bundle)?;
            let component = au::build_au(
                &identity,
                au_type(&dsp),
                &abs_bundle,
                &build_dir.join("au"),
                &deps_dir,
                request.release,
                request.universal,
            )?;
            let dst = out.join(format!("{}.component", identity.slug));
            copy_artifact(&component, &dst)?;
            codesign_macos_if_applicable(&dst)?;
            artifacts.insert(PluginFormat::Au, dst);
        }
    }
    if formats.contains(&PluginFormat::Lv2) {
        // LV2 hosts show a Rust panel's device with their generic controls for now.
        let has_ui = false;
        let resizable_ui = false;
        let bundle = fresh_dir(&out.join(format!("{}.lv2", identity.slug)))?;
        let dst_bin = bundle.join(lv2_binary_filename(&identity.slug));
        copy_artifact(&staged_lib, &dst_bin)?;
        codesign_macos_if_applicable(&dst_bin)?;
        write_if_changed(
            &bundle.join("manifest.ttl"),
            &render_lv2_manifest_ttl(&identity, has_ui),
        )?;
        write_if_changed(
            &bundle.join(format!("{}.ttl", identity.slug)),
            &render_lv2_plugin_ttl_with_options(
                &identity,
                &dsp,
                has_ui,
                dsp.has_serialize,
                resizable_ui,
            ),
        )?;
        artifacts.insert(PluginFormat::Lv2, bundle);
    }
    if formats.contains(&PluginFormat::Standalone) {
        artifacts.insert(
            PluginFormat::Standalone,
            assemble_standalone(&identity, &staged_bin, out)?,
        );
    }

    Ok(PluginBuildResult {
        identity,
        clap_bundle,
        artifacts,
        dsp,
        crate_dir,
        dynamic_abi_library: None,
        build_dir,
    })
}

fn absolutize_path(path: &Path) -> Result<PathBuf, PluginBuildError> {
    if path.is_absolute() {
        Ok(path.to_path_buf())
    } else {
        std::env::current_dir()
            .map(|cwd| cwd.join(path))
            .map_err(|e| {
                PluginBuildError::Io(format!(
                    "failed to resolve current directory for {}: {e}",
                    path.display()
                ))
            })
    }
}

fn create_dir(path: &Path) -> Result<(), PluginBuildError> {
    fs::create_dir_all(path)
        .map_err(|e| PluginBuildError::Io(format!("failed to create {}: {e}", path.display())))
}

/// Removes `path` if present and recreates it empty.
fn fresh_dir(path: &Path) -> Result<PathBuf, PluginBuildError> {
    if path.is_dir() {
        fs::remove_dir_all(path).map_err(|e| {
            PluginBuildError::Io(format!("failed to replace {}: {e}", path.display()))
        })?;
    } else if path.exists() {
        fs::remove_file(path).map_err(|e| {
            PluginBuildError::Io(format!("failed to replace {}: {e}", path.display()))
        })?;
    }
    create_dir(path)?;
    Ok(path.to_path_buf())
}

fn dylib_file_name(lib: &str) -> String {
    if cfg!(target_os = "macos") {
        format!("lib{lib}.dylib")
    } else if cfg!(target_os = "windows") {
        format!("{lib}.dll")
    } else {
        format!("lib{lib}.so")
    }
}

fn exe_file_name(bin: &str) -> String {
    if cfg!(target_os = "windows") {
        format!("{bin}.exe")
    } else {
        bin.to_string()
    }
}

/// Options for one `cargo build` of the generated crate.
struct CargoOptions<'a> {
    release: bool,
    no_default_features: bool,
    base_features: &'a [&'a str],
    inspector: bool,
    dev_telemetry: bool,
    lib: bool,
    bin: Option<&'a str>,
    triple: Option<&'a str>,
    macos_deployment_target: &'a str,
}

fn cargo_build_feature_args(opts: &CargoOptions<'_>) -> Vec<String> {
    let mut args = Vec::new();
    if opts.no_default_features {
        args.push("--no-default-features".to_string());
    }
    let mut features: Vec<&str> = opts.base_features.to_vec();
    if opts.inspector {
        features.push("inspector");
    }
    if opts.dev_telemetry {
        features.push("dev-telemetry");
    }
    if !features.is_empty() {
        args.push("--features".to_string());
        args.push(features.join(","));
    }
    args
}

/// Runs `cargo build` for the generated crate and returns its output directory.
fn cargo_build(
    crate_dir: &Path,
    target_dir: &Path,
    opts: CargoOptions<'_>,
) -> Result<PathBuf, PluginBuildError> {
    let crate_dir = absolutize_path(crate_dir)?;
    let target_dir = absolutize_path(target_dir)?;
    let feature_args = cargo_build_feature_args(&opts);
    let CargoOptions {
        release,
        lib,
        bin,
        triple,
        macos_deployment_target,
        ..
    } = opts;
    let is_macos = cfg!(target_os = "macos") || triple.is_some_and(|t| t.contains("apple-darwin"));
    // Rustc reads `MACOSX_DEPLOYMENT_TARGET` without tracking it in Cargo's fingerprint,
    // so key macOS generated builds by the deployment target inside `target_dir`.
    let effective_target_dir = if is_macos {
        target_dir.join(format!("macos-{macos_deployment_target}"))
    } else {
        target_dir
    };
    let cargo = std::env::var_os("CARGO").unwrap_or_else(|| "cargo".into());
    let mut cmd = Command::new(cargo);
    cmd.current_dir(&crate_dir)
        .arg("build")
        .arg("--manifest-path")
        .arg(crate_dir.join("Cargo.toml"))
        .arg("--target-dir")
        .arg(&effective_target_dir)
        .env_remove("CARGO_TARGET_DIR")
        .env_remove("CARGO_BUILD_TARGET");
    if release {
        cmd.arg("--release");
    }
    if lib {
        cmd.arg("--lib");
    }
    if let Some(bin) = bin {
        cmd.args(["--bin", bin]);
    }
    for arg in &feature_args {
        cmd.arg(arg);
    }
    if let Some(triple) = triple {
        cmd.args(["--target", triple]);
    }
    if is_macos {
        cmd.env("MACOSX_DEPLOYMENT_TARGET", macos_deployment_target);
    }
    run_checked(&mut cmd, "cargo build")?;
    let mut out = effective_target_dir;
    if let Some(triple) = triple {
        out.push(triple);
    }
    out.push(if release { "release" } else { "debug" });
    Ok(out)
}

/// Copies one built binary to `dst`, or merges several with `lipo` on macOS.
fn stage_binary(built: &[PathBuf], dst: &Path) -> Result<(), PluginBuildError> {
    for b in built {
        if !b.is_file() {
            return Err(PluginBuildError::Tool(format!(
                "cargo build did not produce {}",
                b.display()
            )));
        }
    }
    match built {
        [one] => copy_artifact(one, dst),
        many => {
            let _ = fs::remove_file(dst);
            run_checked(
                Command::new("lipo")
                    .arg("-create")
                    .arg("-output")
                    .arg(dst)
                    .args(many),
                "lipo",
            )
        }
    }
}

/// Writes a macOS bundle with `Contents/MacOS/<slug>`, `Info.plist`, and `PkgInfo`.
fn assemble_macos_bundle(
    bundle: &Path,
    executable: &Path,
    slug: &str,
    plist: &str,
    package_type: &str,
) -> Result<PathBuf, PluginBuildError> {
    let bundle = fresh_dir(bundle)?;
    let macos = bundle.join("Contents").join("MacOS");
    create_dir(&macos)?;
    copy_artifact(executable, &macos.join(slug))?;
    write_if_changed(&bundle.join("Contents").join("Info.plist"), plist)?;
    write_if_changed(
        &bundle.join("Contents").join("PkgInfo"),
        &format!("{package_type}????"),
    )?;
    codesign_macos_if_applicable(&bundle)?;
    Ok(bundle)
}

fn assemble_clap(
    identity: &PluginIdentity,
    staged_lib: &Path,
    out: &Path,
    macos_min_os: &str,
) -> Result<PathBuf, PluginBuildError> {
    let dst = out.join(format!("{}.clap", identity.slug));
    if cfg!(target_os = "macos") {
        assemble_macos_bundle(
            &dst,
            staged_lib,
            &identity.slug,
            &render_macos_bundle_plist_with_min_os(identity, &identity.clap_id, macos_min_os),
            "BNDL",
        )
    } else {
        copy_artifact(staged_lib, &dst)?;
        Ok(dst)
    }
}

fn assemble_standalone(
    identity: &PluginIdentity,
    staged_bin: &Path,
    out: &Path,
) -> Result<PathBuf, PluginBuildError> {
    if cfg!(target_os = "macos") {
        return assemble_macos_bundle(
            &out.join(format!("{}.app", identity.slug)),
            staged_bin,
            &identity.slug,
            &render_macos_app_info_plist(identity),
            "APPL",
        );
    }
    let dst = out.join(exe_file_name(&identity.slug));
    copy_artifact(staged_bin, &dst)?;
    Ok(dst)
}

/// Renders a standard macOS `.clap` bundle `Info.plist`.
pub fn render_macos_info_plist(identity: &PluginIdentity) -> String {
    render_macos_bundle_plist(identity, &identity.clap_id)
}

/// Renders a macOS plug-in bundle `Info.plist` with an explicit bundle identifier.
pub fn render_macos_bundle_plist(identity: &PluginIdentity, bundle_id: &str) -> String {
    render_macos_bundle_plist_with_min_os(identity, bundle_id, MACOS_DEPLOYMENT_TARGET)
}

fn render_macos_bundle_plist_with_min_os(
    identity: &PluginIdentity,
    bundle_id: &str,
    min_os: &str,
) -> String {
    format!(
        r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>CFBundleDevelopmentRegion</key>
  <string>English</string>
  <key>CFBundleExecutable</key>
  <string>{}</string>
  <key>CFBundleIdentifier</key>
  <string>{}</string>
  <key>CFBundleInfoDictionaryVersion</key>
  <string>6.0</string>
  <key>CFBundleName</key>
  <string>{}</string>
  <key>CFBundlePackageType</key>
  <string>BNDL</string>
  <key>CFBundleShortVersionString</key>
  <string>{}</string>
  <key>CFBundleSignature</key>
  <string>????</string>
  <key>CFBundleVersion</key>
  <string>{}</string>
  <key>LSMinimumSystemVersion</key>
  <string>{min_os}</string>
  <key>NSHighResolutionCapable</key>
  <true/>
</dict>
</plist>
"#,
        xml_escape(&identity.slug),
        xml_escape(bundle_id),
        xml_escape(&identity.name),
        xml_escape(&identity.version),
        xml_escape(&identity.version),
    )
}

/// Renders a standard macOS `.app` bundle `Info.plist` for standalone hosts.
pub fn render_macos_app_info_plist(identity: &PluginIdentity) -> String {
    format!(
        r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>CFBundleDevelopmentRegion</key>
  <string>English</string>
  <key>CFBundleExecutable</key>
  <string>{}</string>
  <key>CFBundleIdentifier</key>
  <string>{}.standalone</string>
  <key>CFBundleInfoDictionaryVersion</key>
  <string>6.0</string>
  <key>CFBundleName</key>
  <string>{}</string>
  <key>CFBundlePackageType</key>
  <string>APPL</string>
  <key>CFBundleShortVersionString</key>
  <string>{}</string>
  <key>CFBundleSignature</key>
  <string>????</string>
  <key>CFBundleVersion</key>
  <string>{}</string>
  <key>LSMinimumSystemVersion</key>
  <string>{MACOS_DEPLOYMENT_TARGET}</string>
  <key>NSHighResolutionCapable</key>
  <true/>
</dict>
</plist>
"#,
        xml_escape(&identity.slug),
        xml_escape(&identity.clap_id),
        xml_escape(&identity.name),
        xml_escape(&identity.version),
        xml_escape(&identity.version),
    )
}

fn codesign_macos_if_applicable(target: &Path) -> Result<(), PluginBuildError> {
    #[cfg(target_os = "macos")]
    {
        let sign_id = std::env::var("GEDK_FX_CODESIGN_IDENTITY")
            .ok()
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| "-".to_string());
        run_checked(
            Command::new("codesign")
                .args(["--force", "--sign", &sign_id])
                .arg(target),
            "codesign",
        )?;
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = target;
    }
    Ok(())
}

/// The module id of an entry's Rust panel: `effects/gain.gedk` has `effects/gain.panel.rs`.
pub fn rust_panel_id(entry: &str) -> String {
    let stem = entry.strip_suffix(".gedk").unwrap_or(entry);
    format!("{stem}.panel.rs")
}

fn entry_stem_from_id(entry: &str) -> String {
    let file = entry.rsplit('/').next().unwrap_or(entry);
    file.strip_suffix(".gedk").unwrap_or(file).to_string()
}

fn write_if_changed(path: &Path, content: &str) -> Result<(), PluginBuildError> {
    if let Ok(existing) = fs::read_to_string(path)
        && existing == content
    {
        return Ok(());
    }
    fs::write(path, content)
        .map_err(|e| PluginBuildError::Io(format!("failed to write {}: {e}", path.display())))
}

fn run_checked(cmd: &mut Command, label: &str) -> Result<(), PluginBuildError> {
    let out = cmd
        .output()
        .map_err(|e| PluginBuildError::Tool(format!("{label} failed to launch: {e}")))?;
    if !out.status.success() {
        return Err(PluginBuildError::Tool(format!(
            "{label} exited with {}:\nstdout:\n{}\nstderr:\n{}",
            out.status,
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        )));
    }
    Ok(())
}

fn copy_artifact(src: &Path, dst: &Path) -> Result<(), PluginBuildError> {
    if dst.exists() {
        if dst.is_dir() {
            fs::remove_dir_all(dst).map_err(|e| {
                PluginBuildError::Io(format!("failed to replace {}: {e}", dst.display()))
            })?;
        } else {
            fs::remove_file(dst).map_err(|e| {
                PluginBuildError::Io(format!("failed to replace {}: {e}", dst.display()))
            })?;
        }
    }
    if src.is_dir() {
        copy_dir_recursive(src, dst)
    } else {
        fs::copy(src, dst).map_err(|e| {
            PluginBuildError::Io(format!(
                "failed to copy {} to {}: {e}",
                src.display(),
                dst.display()
            ))
        })?;
        Ok(())
    }
}

fn copy_dir_recursive(src: &Path, dst: &Path) -> Result<(), PluginBuildError> {
    fs::create_dir_all(dst)
        .map_err(|e| PluginBuildError::Io(format!("failed to create {}: {e}", dst.display())))?;
    for entry in fs::read_dir(src)
        .map_err(|e| PluginBuildError::Io(format!("failed to read {}: {e}", src.display())))?
    {
        let entry = entry.map_err(|e| PluginBuildError::Io(e.to_string()))?;
        let target = dst.join(entry.file_name());
        let ty = entry
            .file_type()
            .map_err(|e| PluginBuildError::Io(e.to_string()))?;
        if ty.is_dir() {
            copy_dir_recursive(&entry.path(), &target)?;
        } else {
            fs::copy(entry.path(), &target).map_err(|e| {
                PluginBuildError::Io(format!(
                    "failed to copy {} to {}: {e}",
                    entry.path().display(),
                    target.display()
                ))
            })?;
        }
    }
    Ok(())
}

fn xml_escape(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&apos;")
}

#[cfg(test)]
mod build_isolation_tests {
    use super::*;

    #[test]
    fn cargo_build_isolates_standalone_io_feature() {
        let lib_args = cargo_build_feature_args(&CargoOptions {
            release: true,
            no_default_features: true,
            base_features: &["clap", "lv2"],
            inspector: false,
            dev_telemetry: false,
            lib: true,
            bin: None,
            triple: None,
            macos_deployment_target: MACOS_DEPLOYMENT_TARGET,
        });
        assert_eq!(
            lib_args,
            vec!["--no-default-features", "--features", "clap,lv2"]
        );

        let standalone_args = cargo_build_feature_args(&CargoOptions {
            release: true,
            no_default_features: true,
            base_features: &["standalone"],
            inspector: true,
            dev_telemetry: false,
            lib: false,
            bin: Some("fx"),
            triple: None,
            macos_deployment_target: MACOS_DEPLOYMENT_TARGET,
        });
        assert_eq!(
            standalone_args,
            vec![
                "--no-default-features",
                "--features",
                "standalone,inspector"
            ]
        );
    }

    #[test]
    fn plain_effects_compile_directly_to_native_rust_dsp() {
        use gedk_fx_compiler::MemoryModules;

        let mut m = MemoryModules::new();
        m.insert(
            "plain.gedk",
            "import { createPlugin, useDsp } from \"gedk/std\";\n\
             function Plain() {\n\
               useDsp((input: SignalBus<1>): SignalBus<1> => input.map((x) => x * 0.5));\n\
               return null;\n\
             }\n\
             export default createPlugin(Plain, { name: \"P\", description: \"P\", inputs: [\"L\"], outputs: [\"L\"] });\n",
        );
        let out_dir = tempfile::tempdir().unwrap();
        let mut req = PluginBuildRequest::new("plain.gedk", out_dir.path());
        req.mode = GenerationMode::Library;

        let res = build_plugin(&req, &m).expect("plain library build");
        assert!(res.dsp.rust.contains("pub struct Dsp"));
        assert!(res.dsp.rust.contains("pub fn display_buffer"));
        assert_eq!(au_type(&res.dsp), "aufx");
    }

    #[test]
    fn serialize_fft_and_zero_output_effects_compile_to_native_rust_dsp() {
        use gedk_fx_compiler::{FsModules, MemoryModules};

        let examples =
            FsModules::new(PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../examples"));
        let out_dir = tempfile::tempdir().unwrap();
        let mut req = PluginBuildRequest::new("peak_hold.gedk", out_dir.path());
        req.mode = GenerationMode::Library;
        let res = build_plugin(&req, &examples).expect("peak_hold.gedk");
        assert!(res.dsp.rust.contains("pub struct Dsp"), "peak_hold.gedk");

        let mut m = MemoryModules::new();
        m.insert(
            "spectrum.gedk",
            "import { fftMagnitude } from \"gedk/core\";\n\
             import { createPlugin, useDsp, useSignal } from \"gedk/std\";\n\
             function Spectrum() {\n\
               const dsp = useDsp((input: SignalBus<2>) => ({\n\
                 output: input,\n\
                 signals: { spec: fftMagnitude((input[0] + input[1]) * 0.5, { size: 256 }) },\n\
               }));\n\
               useSignal(dsp.spec, { name: \"Spectrum\" });\n\
               return null;\n\
             }\n\
             export default createPlugin(Spectrum, { name: \"Spectrum\", inputs: [\"L\", \"R\"], outputs: [\"L\", \"R\"] });\n",
        );
        let out_dir = tempfile::tempdir().unwrap();
        let mut req = PluginBuildRequest::new("spectrum.gedk", out_dir.path());
        req.mode = GenerationMode::Library;
        let res = build_plugin(&req, &m).expect("spectrum.gedk");
        assert!(res.dsp.rust.contains("pub struct Dsp"), "spectrum.gedk");

        m.insert(
            "midi_thru.gedk",
            "import { createPlugin, useMidi } from \"gedk/std\";\n\
             function MidiThru() {\n\
               useMidi((ev: MidiEvent) => ev);\n\
               return null;\n\
             }\n\
             export default createPlugin(MidiThru, { name: \"MIDI Thru\", inputs: [], outputs: [] });\n",
        );
        let out_dir = tempfile::tempdir().unwrap();
        let mut req = PluginBuildRequest::new("midi_thru.gedk", out_dir.path());
        req.mode = GenerationMode::Library;
        let res = build_plugin(&req, &m).expect("midi_thru build");
        assert_eq!(res.dsp.meta.num_inputs, 0);
        assert_eq!(res.dsp.meta.num_outputs, 0);
        assert!(res.dsp.has_midi_in);
        assert!(res.dsp.has_midi_out);
        assert_eq!(au_type(&res.dsp), "aumi");
    }
}
