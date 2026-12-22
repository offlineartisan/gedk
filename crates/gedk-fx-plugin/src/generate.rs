//! Per-effect Rust crate generation across plug-in bundle, embeddable library,
//! and dynamic ABI modes.

use std::fmt;
use std::fmt::Write as _;
use std::path::{Path, PathBuf};

use gedk_fx_compiler::{
    AudioBusMeta, CompiledNativeDsp, NativeParamCurve, NativeParamKind,
};

use crate::identity::PluginIdentity;
use crate::{latency_from_pdc, tail_from_ext};

/// Packaging mode for a generated Rust effect crate.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum GenerationMode {
    /// Standalone crate for CLAP, AU v2, LV2, and Standalone.
    #[default]
    PluginBundle,
    /// Embeddable Rust library crate with no plug-in export macros enabled by default.
    Library,
    /// Lightweight `cdylib` exporting `gedk_fx_device_entry_v1` with zero plug-in/windowing/audio deps.
    DynamicAbi,
}

impl GenerationMode {
    /// Parses a CLI mode string (`bundle`, `library`, `dynamic-abi`).
    pub fn parse(s: &str) -> Result<Self, String> {
        match s.trim().to_ascii_lowercase().as_str() {
            "bundle" | "plugin-bundle" | "plugin" => Ok(GenerationMode::PluginBundle),
            "library" | "lib" => Ok(GenerationMode::Library),
            "dynamic-abi" | "dynamic" | "abi" => Ok(GenerationMode::DynamicAbi),
            other => Err(format!(
                "unknown mode `{other}` (expected `bundle`, `library`, or `dynamic-abi`)"
            )),
        }
    }

    pub fn as_str(&self) -> &'static str {
        match self {
            GenerationMode::PluginBundle => "bundle",
            GenerationMode::Library => "library",
            GenerationMode::DynamicAbi => "dynamic-abi",
        }
    }
}

impl fmt::Display for GenerationMode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// How a generated `Cargo.toml` references `gedk-fx-plugin-runtime` or `gedk-fx-ui`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DependencySpec {
    Path(PathBuf),
    Git {
        url: String,
        rev: Option<String>,
        branch: Option<String>,
        tag: Option<String>,
    },
    Version(String),
    Workspace,
}

impl DependencySpec {
    /// Renders an inline TOML dependency table with `default-features = false`.
    pub fn render_toml(&self) -> String {
        self.render_toml_with_features(&[])
    }

    /// Renders an inline TOML dependency table with `default-features = false`
    /// and optional extra Cargo `features`.
    pub fn render_toml_with_features(&self, features: &[&str]) -> String {
        let mut parts = match self {
            DependencySpec::Path(p) => vec![format!("path = {}", toml_path(p))],
            DependencySpec::Git {
                url,
                rev,
                branch,
                tag,
            } => {
                let mut p = vec![format!("git = {}", rust_str(url))];
                if let Some(r) = rev {
                    p.push(format!("rev = {}", rust_str(r)));
                }
                if let Some(b) = branch {
                    p.push(format!("branch = {}", rust_str(b)));
                }
                if let Some(t) = tag {
                    p.push(format!("tag = {}", rust_str(t)));
                }
                p
            }
            DependencySpec::Version(v) => vec![format!("version = {}", rust_str(v))],
            DependencySpec::Workspace => vec!["workspace = true".to_string()],
        };
        parts.push("default-features = false".to_string());
        if !features.is_empty() {
            let quoted: Vec<String> = features.iter().map(|f| rust_str(f)).collect();
            parts.push(format!("features = [{}]", quoted.join(", ")));
        }
        format!("{{ {} }}", parts.join(", "))
    }
}

/// Configuration controlling `Cargo.toml` and `src/` emission in [`generate_crate_with_config`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CrateGenConfig {
    pub mode: GenerationMode,
    pub runtime_dep: DependencySpec,
    /// Emit an empty `[workspace]` table so Cargo isolates the crate from parent workspaces.
    pub emit_workspace_table: bool,
    /// Emit `[profile.release]` settings.
    pub emit_profile_tables: bool,
}

impl CrateGenConfig {
    /// Default configuration for `mode` using a local path dependency to `gedk-fx-plugin-runtime`.
    pub fn for_mode(mode: GenerationMode, runtime_dir: impl Into<PathBuf>) -> Self {
        let standalone_tables = matches!(
            mode,
            GenerationMode::PluginBundle | GenerationMode::DynamicAbi
        );
        Self {
            mode,
            runtime_dep: DependencySpec::Path(runtime_dir.into()),
            emit_workspace_table: standalone_tables,
            emit_profile_tables: standalone_tables,
        }
    }
}

/// Source files of one generated effect crate.
#[derive(Debug, Clone)]
pub struct CrateSources {
    pub cargo_toml: String,
    pub lib_rs: String,
    pub main_rs: Option<String>,
    pub dsp_rs: Option<String>,
    /// The device's Rust gedk panel (`<entry>.panel.rs`), copied to `src/panel.rs`.
    pub panel_rs: Option<String>,
}

/// Cargo package name of the generated crate.
pub fn package_name(identity: &PluginIdentity) -> String {
    format!("gedk-fx-{}", identity.slug)
}

/// Library name of the generated crate (also the cdylib file stem).
pub fn lib_name(identity: &PluginIdentity) -> String {
    format!("gedk_fx_{}", identity.slug.replace('-', "_"))
}

/// Binary name of the generated standalone target.
pub fn bin_name(identity: &PluginIdentity) -> String {
    format!("gedk-fx-{}-standalone", identity.slug)
}

fn rust_str(s: &str) -> String {
    format!("{s:?}")
}

fn optional_u8(v: Option<u8>) -> String {
    match v {
        Some(n) => format!("Some({n})"),
        None => "None".to_string(),
    }
}

fn f64_lit(v: f64) -> String {
    if v.is_finite() {
        format!("{v:?}")
    } else {
        "0.0".to_string()
    }
}

fn toml_path(p: &Path) -> String {
    format!("'{}'", p.to_string_lossy())
}

/// Formats a parameter unit suffix for host display (leading space unless empty or already spaced).
fn format_unit(unit: Option<&str>) -> String {
    match unit {
        Some(u) if !u.is_empty() => {
            if u.starts_with(' ') {
                u.to_string()
            } else {
                format!(" {u}")
            }
        }
        _ => String::new(),
    }
}

fn plugin_feature(name: &str) -> String {
    let variant = match name {
        "instrument" => "Instrument",
        "audio-effect" => "AudioEffect",
        "note-effect" => "NoteEffect",
        "analyzer" => "Analyzer",
        "synthesizer" => "Synthesizer",
        "sampler" => "Sampler",
        "drum" => "Drum",
        "drum-machine" => "DrumMachine",
        "filter" => "Filter",
        "phaser" => "Phaser",
        "equalizer" => "Equalizer",
        "de-esser" => "Deesser",
        "phase-vocoder" => "PhaseVocoder",
        "granular" => "Granular",
        "frequency-shifter" => "FrequencyShifter",
        "pitch-shifter" => "PitchShifter",
        "distortion" => "Distortion",
        "transient-shaper" => "TransientShaper",
        "compressor" => "Compressor",
        "expander" => "Expander",
        "gate" => "Gate",
        "limiter" => "Limiter",
        "flanger" => "Flanger",
        "chorus" => "Chorus",
        "delay" => "Delay",
        "reverb" => "Reverb",
        "tremolo" => "Tremolo",
        "glitch" => "Glitch",
        "utility" => "Utility",
        "pitch-correction" => "PitchCorrection",
        "restoration" => "Restoration",
        "multi-effects" => "MultiEffects",
        "mixing" => "Mixing",
        "mastering" => "Mastering",
        "mono" => "Mono",
        "stereo" => "Stereo",
        "surround" => "Surround",
        "ambisonic" => "Ambisonic",
        other => return format!("PluginFeature::Custom({})", rust_str(other)),
    };
    format!("PluginFeature::{variant}")
}

fn param_scale_expr(curve: NativeParamCurve) -> String {
    match curve {
        NativeParamCurve::Linear => "ParamScale::Linear".to_string(),
        NativeParamCurve::Log(None) => "ParamScale::Log(None)".to_string(),
        NativeParamCurve::Log(Some(c)) => format!("ParamScale::Log(Some({}))", f64_lit(c)),
        NativeParamCurve::Sqr(None) => "ParamScale::Sqr(None)".to_string(),
        NativeParamCurve::Sqr(Some(e)) => format!("ParamScale::Sqr(Some({}))", f64_lit(e)),
    }
}

fn split_buses(buses: &[AudioBusMeta], fallback_total: usize) -> (u32, Vec<&AudioBusMeta>) {
    if buses.is_empty() {
        return (fallback_total as u32, Vec::new());
    }
    let main_idx = buses.iter().position(|b| b.is_main).unwrap_or(0);
    let main_ch = buses[main_idx].channels.len() as u32;
    let aux = buses
        .iter()
        .enumerate()
        .filter(|(i, _)| *i != main_idx)
        .map(|(_, b)| b)
        .collect();
    (main_ch, aux)
}

fn render_aux_buses(buses: &[&AudioBusMeta]) -> String {
    let items: Vec<String> = buses
        .iter()
        .map(|b| {
            format!(
                "AudioBusSpec {{ name: {}, channels: {}, is_main: false, optional: {} }}",
                rust_str(&b.name),
                b.channels.len(),
                b.optional,
            )
        })
        .collect();
    items.join(", ")
}

/// Renders the generated crate in [`GenerationMode::PluginBundle`] using local runtime path.
pub fn generate_crate(
    identity: &PluginIdentity,
    dsp: &CompiledNativeDsp,
    runtime_dir: &Path,
) -> CrateSources {
    let config = CrateGenConfig::for_mode(GenerationMode::PluginBundle, runtime_dir);
    generate_crate_with_config(identity, dsp, &config)
}

/// Renders the generated crate for one effect according to `config`.
pub fn generate_crate_with_config(
    identity: &PluginIdentity,
    dsp: &CompiledNativeDsp,
    config: &CrateGenConfig,
) -> CrateSources {
    generate_crate_with_panel(identity, dsp, None, config)
}

/// How a generated `Cargo.toml` references `gedk-fx-ui`: beside `gedk-fx-plugin-runtime`, from the same
/// path's parent folder, git repository, version or workspace.
pub fn gedk_fx_ui_dep(runtime_dep: &DependencySpec) -> DependencySpec {
    match runtime_dep {
        DependencySpec::Path(p) => DependencySpec::Path(
            p.parent()
                .map(|parent| parent.join("gedk-fx-ui"))
                .unwrap_or_else(|| PathBuf::from("gedk-fx-ui")),
        ),
        other => other.clone(),
    }
}

/// Turns a source name such as `gainDb`, `peak_l` or `Gain (dB)` into a Rust constant name such
/// as `GAIN_DB`, `PEAK_L` or `GAIN_DB`.
pub fn constant_name(source: &str) -> String {
    let mut out = String::new();
    let mut prev_lower_or_digit = false;
    for c in source.chars() {
        if c.is_ascii_alphanumeric() {
            if c.is_ascii_uppercase() && prev_lower_or_digit && !out.ends_with('_') {
                out.push('_');
            }
            out.push(c.to_ascii_uppercase());
            prev_lower_or_digit = c.is_ascii_lowercase() || c.is_ascii_digit();
        } else {
            if !out.is_empty() && !out.ends_with('_') {
                out.push('_');
            }
            prev_lower_or_digit = false;
        }
    }
    while out.ends_with('_') {
        out.pop();
    }
    if out.is_empty() || out.starts_with(|c: char| c.is_ascii_digit()) {
        out.insert_str(0, "ID_");
    }
    out
}

/// The `params` module of a crate whose panel is Rust: one `ParamId`, `MeterId` or `DisplayId`
/// constant per slider, meter and display buffer, named after its source name.
pub fn render_params_module(dsp: &CompiledNativeDsp) -> String {
    let mut used = std::collections::BTreeSet::new();
    let mut unique = |base: String| {
        let mut name = base.clone();
        let mut n = 2;
        while !used.insert(name.clone()) {
            name = format!("{base}_{n}");
            n += 1;
        }
        name
    };
    let mut out = String::from(
        "/// The ids of this device's parameters, meters and display buffers, named after their\n\
         /// source names, for its panel.\n\
         pub mod params {\n    #[allow(unused_imports)]\n    use gedk_fx_ui::{DisplayId, MeterId, ParamId};\n",
    );
    for (i, p) in dsp.params.iter().enumerate() {
        let name = unique(constant_name(p.var_name.as_deref().unwrap_or(&p.name)));
        let _ = writeln!(out, "    /// The `{}` slider.", p.name.replace('`', "'"));
        let _ = writeln!(out, "    pub const {name}: ParamId = ParamId({i});");
    }
    for (i, m) in dsp.meters.iter().enumerate() {
        let name = unique(constant_name(&m.var_name));
        let _ = writeln!(out, "    /// The `{}` meter.", m.name.replace('`', "'"));
        let _ = writeln!(out, "    pub const {name}: MeterId = MeterId({i});");
    }
    for (i, d) in dsp.display_buffers.iter().enumerate() {
        let name = unique(constant_name(&d.name));
        let _ = writeln!(out, "    /// The `{}` display buffer.", d.name.replace('`', "'"));
        let _ = writeln!(out, "    pub const {name}: DisplayId = DisplayId({i});");
    }
    out.push_str("}\n");
    out
}

/// Renders the generated crate like [`generate_crate_with_config`]. With `rust_panel`, the source
/// of the device's `<entry>.panel.rs`, the crate gets that panel as `src/panel.rs`, a `params`
/// module, and an editor that hosts the panel's `Panel` type through gedk.
pub fn generate_crate_with_panel(
    identity: &PluginIdentity,
    dsp: &CompiledNativeDsp,
    rust_panel: Option<&str>,
    config: &CrateGenConfig,
) -> CrateSources {
    let pkg = package_name(identity);
    let lib = lib_name(identity);
    let bin = bin_name(identity);

    let crate_types = match config.mode {
        GenerationMode::PluginBundle | GenerationMode::DynamicAbi => r#"["cdylib", "rlib"]"#,
        GenerationMode::Library => r#"["rlib"]"#,
    };

    let mut cargo_toml = format!(
        r#"# Generated by gedk-fx. Do not edit.
[package]
name = "{pkg}"
version = "0.0.0"
edition = "2024"
publish = false

[lib]
name = "{lib}"
path = "src/lib.rs"
crate-type = {crate_types}
"#
    );

    if config.mode == GenerationMode::PluginBundle {
        let _ = write!(
            cargo_toml,
            r#"
[[bin]]
name = "{bin}"
path = "src/main.rs"
"#
        );
    }

    match config.mode {
        GenerationMode::PluginBundle => {
            cargo_toml.push_str(
                r#"
[features]
default = ["clap", "lv2"]
clap = ["gedk-fx-plugin-runtime/nih-plug"]
lv2 = ["gedk-fx-plugin-runtime/lv2"]
standalone = ["gedk-fx-plugin-runtime/nih-plug", "gedk-fx-plugin-runtime/standalone-io"]
inspector = ["gedk-fx-plugin-runtime/inspector"]
dev-telemetry = ["gedk-fx-plugin-runtime/dev-telemetry"]
"#,
            );
        }
        GenerationMode::Library => {
            cargo_toml.push_str(
                r#"
[features]
default = []
clap = ["gedk-fx-plugin-runtime/nih-plug"]
lv2 = ["gedk-fx-plugin-runtime/lv2"]
dynamic-abi = []
windowing = ["gedk-fx-plugin-runtime/windowing"]
inspector = ["gedk-fx-plugin-runtime/inspector"]
dev-telemetry = ["gedk-fx-plugin-runtime/dev-telemetry"]
"#,
            );
        }
        GenerationMode::DynamicAbi => {
            cargo_toml.push_str(
                r#"
[features]
default = []
"#,
            );
        }
    }

    let runtime_features: &[&str] = if rust_panel.is_some() {
        &["gedk"]
    } else {
        &[]
    };
    let _ = write!(
        cargo_toml,
        "\n[dependencies]\ngedk-fx-plugin-runtime = {}\n",
        config
            .runtime_dep
            .render_toml_with_features(runtime_features),
    );
    if rust_panel.is_some() {
        let _ = writeln!(
            cargo_toml,
            "gedk-fx-ui = {}",
            gedk_fx_ui_dep(&config.runtime_dep).render_toml(),
        );
    }
    if config.emit_profile_tables {
        cargo_toml.push_str("\n[profile.release]\nlto = \"thin\"\n");
    }
    if config.emit_workspace_table {
        cargo_toml.push_str("\n[workspace]\n");
    }

    let mut params = String::new();
    for p in &dsp.params {
        let kind = match p.kind {
            NativeParamKind::Choice => "Choice",
            NativeParamKind::Toggle => "Toggle",
            NativeParamKind::Continuous => "Continuous",
        };
        let choices: Vec<String> = p.labels.iter().map(|c| rust_str(c)).collect();
        let unit = format_unit(p.unit.as_deref());
        let _ = writeln!(
            params,
            "        ParamSpec {{ number: {}, name: {}, label: {}, kind: ParamKind::{kind}, default: {}, min: {}, max: {}, step: {}, choices: &[{}], scale: {}, hidden: {}, unit: {}, midi_cc: {}, smooth_ms: 0.0 }},",
            p.number,
            rust_str(&p.name),
            rust_str(&p.name),
            f64_lit(p.default),
            f64_lit(p.min),
            f64_lit(p.max),
            f64_lit(p.step),
            choices.join(", "),
            param_scale_expr(p.scale),
            p.hidden,
            rust_str(&unit),
            optional_u8(p.midi_cc),
        );
    }
    let meters: Vec<String> = dsp.meters.iter().map(|m| rust_str(&m.name)).collect();
    let displays: Vec<String> = dsp
        .display_buffers
        .iter()
        .map(|d| {
            format!(
                "DisplaySpec {{ name: {}, len: {} }}",
                rust_str(&d.name),
                d.length
            )
        })
        .collect();
    let resources: Vec<String> = dsp.resources.iter().map(|r| rust_str(r)).collect();

    let features: Vec<String> = identity
        .clap_features
        .iter()
        .map(|f| plugin_feature(f))
        .collect();
    let fuid: Vec<String> = identity
        .vst3_fuid
        .iter()
        .map(|b| format!("0x{b:02x}"))
        .collect();

    let (main_in, aux_in) = split_buses(&dsp.meta.input_buses, dsp.meta.num_inputs);
    let (main_out, aux_out) = split_buses(&dsp.meta.output_buses, dsp.meta.num_outputs);
    let aux_in_rendered = render_aux_buses(&aux_in);
    let aux_out_rendered = render_aux_buses(&aux_out);

    let midi_in = if dsp.has_midi_in {
        "MidiIoConfig::Full"
    } else {
        "MidiIoConfig::None"
    };
    let midi_out = if dsp.has_midi_out {
        "MidiIoConfig::Full"
    } else {
        "MidiIoConfig::None"
    };
    // Audio-producing MIDI instruments default to 8 voices; hosts can reconfigure at runtime.
    let nvoices = if dsp.meta.num_inputs == 0 && dsp.meta.num_outputs > 0 && dsp.has_midi_in {
        "Some(8)"
    } else {
        "None"
    };
    let ui_size = if rust_panel.is_some() {
        "Some(<panel::Panel as gedk_fx_ui::DevicePanel>::SIZE)"
    } else {
        "None"
    };
    let retina = dsp.meta.retina;
    let panel_const = if rust_panel.is_some() {
        "    const GEDK_PANEL: Option<gedk_fx_ui::PanelSpec> =\n        Some(gedk_fx_ui::PanelSpec::of::<panel::Panel>());\n"
    } else {
        ""
    };

    let mut lib_rs = String::new();
    let _ = writeln!(
        lib_rs,
        "// Generated by gedk-fx from {} ({}). Do not edit.",
        identity.slug,
        config.mode.as_str()
    );
    lib_rs.push_str("#![allow(warnings, clippy::all)]\n\n");
    lib_rs.push_str("#[path = \"dsp.rs\"]\nmod dsp;\n");
    if rust_panel.is_some() {
        lib_rs.push_str("#[path = \"panel.rs\"]\nmod panel;\n\n");
        lib_rs.push_str(&render_params_module(dsp));
    }
    lib_rs.push_str(
        "\nuse gedk_fx_plugin_runtime::{\n    AudioBusSpec, BusLayoutSpec, Device, DisplaySpec, EffectSpec, Engine, MidiIoConfig,\n    PanelSizes, ParamKind, ParamScale, ParamSpec, PluginFeature, new_link,\n};\n\n",
    );
    lib_rs.push_str(
        "/// The generated effect.\npub struct Fx;\n\ngedk_fx_plugin_runtime::impl_native_dsp!(dsp::Dsp);\n\n",
    );
    let _ = write!(
        lib_rs,
        r#"impl EffectSpec for Fx {{
    type Dsp = dsp::Dsp;

    const NAME: &'static str = {name};
    const VENDOR: &'static str = {vendor};
    const URL: &'static str = {url};
    const VERSION: &'static str = {version};
    const DESCRIPTION: &'static str = {desc};
    const CLAP_ID: &'static str = {clap_id};
    const LV2_URI: &'static str = {lv2_uri};
    const VST3_CLASS_ID: [u8; 16] = [{fuid}];
    const FEATURES: &'static [PluginFeature] = &[{features}];
    const BUS_LAYOUTS: &'static [BusLayoutSpec] = &[BusLayoutSpec {{
        main_input_channels: {main_in},
        main_output_channels: {main_out},
        aux_inputs: &[{aux_in}],
        aux_outputs: &[{aux_out}],
    }}];

    const PARAMS: &'static [ParamSpec] = &[
{params}    ];
    const METERS: &'static [&'static str] = &[{meters}];
    const METER_NAMES: &'static [&'static str] = &[{meters}];
    const DISPLAYS: &'static [DisplaySpec] = &[{displays}];
    const RESOURCES: &'static [&'static str] = &[{resources}];

    const LATENCY: u32 = {latency};
    const TAIL: u32 = {tail};
    const MIDI_INPUT: MidiIoConfig = {midi_in};
    const MIDI_OUTPUT: MidiIoConfig = {midi_out};
    const NVOICES: Option<u32> = {nvoices};
    const HAS_SERIALIZE: bool = {serialize};
    const RETINA: bool = {retina};
    const UI_SIZE: Option<(u32, u32)> = {ui_size};
    const UI_SIZES: Option<PanelSizes> = None;
{panel_const}}}

/// Creates a format-independent [`Engine`] for this effect.
pub fn create_engine() -> Engine<Fx> {{
    Engine::<Fx>::new(new_link::<Fx>())
}}

/// Creates a type-erased [`Device`] ready to plug into a host device chain.
pub fn create_device() -> Box<dyn Device> {{
    Box::new(create_engine())
}}
"#,
        name = rust_str(&identity.name),
        vendor = rust_str(&identity.vendor),
        url = rust_str(&identity.url),
        version = rust_str(&identity.version),
        desc = rust_str(&identity.description),
        clap_id = rust_str(&identity.clap_id),
        lv2_uri = rust_str(&identity.lv2_uri),
        fuid = fuid.join(", "),
        features = features.join(", "),
        main_in = main_in,
        main_out = main_out,
        aux_in = aux_in_rendered,
        aux_out = aux_out_rendered,
        params = params,
        meters = meters.join(", "),
        displays = displays.join(", "),
        resources = resources.join(", "),
        latency = latency_from_pdc(dsp.pdc_delay),
        tail = tail_from_ext(dsp.ext_tail_size),
        midi_in = midi_in,
        midi_out = midi_out,
        nvoices = nvoices,
        serialize = dsp.has_serialize,
        retina = retina,
        ui_size = ui_size,
        panel_const = panel_const,
    );

    match config.mode {
        GenerationMode::PluginBundle => {
            lib_rs.push_str(
                r#"
#[cfg(feature = "clap")]
gedk_fx_plugin_runtime::export_clap!(Fx);
#[cfg(feature = "lv2")]
gedk_fx_plugin_runtime::export_lv2!(Fx);

#[cfg(feature = "inspector")]
gedk_fx_plugin_runtime::export_inspector!();
#[cfg(feature = "dev-telemetry")]
gedk_fx_plugin_runtime::export_dev_telemetry!();
"#,
            );
        }
        GenerationMode::Library => {
            lib_rs.push_str(
                r#"
#[cfg(feature = "clap")]
gedk_fx_plugin_runtime::export_clap!(Fx);
#[cfg(feature = "lv2")]
gedk_fx_plugin_runtime::export_lv2!(Fx);
#[cfg(feature = "dynamic-abi")]
gedk_fx_plugin_runtime::export_dynamic_abi!(Fx);
#[cfg(feature = "inspector")]
gedk_fx_plugin_runtime::export_inspector!();
#[cfg(feature = "dev-telemetry")]
gedk_fx_plugin_runtime::export_dev_telemetry!();
"#,
            );
        }
        GenerationMode::DynamicAbi => {
            lib_rs.push_str("\ngedk_fx_plugin_runtime::export_dynamic_abi!(Fx);\n");
        }
    }

    let main_rs = (config.mode == GenerationMode::PluginBundle).then(|| {
        format!(
            "// Generated by gedk-fx. Do not edit.\nfn main() {{\n    gedk_fx_plugin_runtime::standalone::main::<{lib}::Fx>();\n}}\n"
        )
    });

    CrateSources {
        cargo_toml,
        lib_rs,
        main_rs,
        dsp_rs: Some(dsp.rust.clone()),
        panel_rs: rust_panel.map(str::to_string),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::identity::{EffectIdentityInput, PluginIdentityOverrides, derive_plugin_identity};
    use gedk_fx_compiler::{MemoryModules, NativeDspOptions, check_program};

    fn compile_sample(entry: &str, src: &str) -> (PluginIdentity, CompiledNativeDsp) {
        let mut mods = MemoryModules::new();
        mods.insert(entry, src);
        let opts = NativeDspOptions::default();
        let checked = check_program(entry, &mods).expect("check_program");
        let dsp = checked.emit_native_dsp(&opts).expect("emit_native_dsp");
        let stem = entry.strip_suffix(".gedk").unwrap_or(entry);
        let id = derive_plugin_identity(
            &EffectIdentityInput::from_native_meta(stem, &dsp.meta),
            &PluginIdentityOverrides::default(),
        )
        .expect("identity");
        (id, dsp)
    }

    #[test]
    fn unit_formatting_adds_leading_space_when_non_empty() {
        assert_eq!(format_unit(Some("Hz")), " Hz");
        assert_eq!(format_unit(Some("dB")), " dB");
        assert_eq!(format_unit(Some(" %")), " %");
        assert_eq!(format_unit(Some("")), "");
        assert_eq!(format_unit(None), "");
    }

    #[test]
    fn features_map_to_format_agnostic_plugin_features() {
        assert_eq!(plugin_feature("audio-effect"), "PluginFeature::AudioEffect");
        assert_eq!(plugin_feature("note-effect"), "PluginFeature::NoteEffect");
        assert_eq!(plugin_feature("weird"), "PluginFeature::Custom(\"weird\")");
    }

    #[test]
    fn library_mode_has_lean_defaults_no_workspace_table_and_configurable_deps() {
        let src = r#"
import { bus, createPlugin, select, useDsp, useParam } from "gedk/std";

function SidechainDuck() {
  const bypass = useParam({
    id: "bypass",
    name: "Bypass",
    default: 1,
    min: 0,
    max: 1,
    step: 1,
  });
  const thresh = useParam({
    id: "thresh",
    name: "Threshold",
    unit: "dB",
    default: -12,
    min: -48,
    max: 0,
    step: 0.5,
  });
  useDsp(
    (input: SignalBus<4>, p: { bypass: Signal; thresh: Signal }): SignalBus<2> => {
      const g = select(p.bypass > 0.5, 1, (input[2] + input[3]) * 0 + p.thresh * 0 + 1);
      return bus(input[0] * g, input[1] * g);
    },
    { bypass, thresh },
  );
  return null;
}

export default createPlugin(SidechainDuck, {
  name: "Sidechain Duck",
  description: "Ducks main bus by sidechain",
  buses: {
    main: {
      inputs: ["L", "R"],
      outputs: ["L", "R"],
    },
    auxInputs: [
      { name: "Sidechain", channels: ["SC L", "SC R"], optional: true },
    ],
  },
});
"#;
        let (id, fx) = compile_sample("duck.gedk", src);
        let cfg = CrateGenConfig {
            mode: GenerationMode::Library,
            runtime_dep: DependencySpec::Workspace,
            emit_workspace_table: false,
            emit_profile_tables: false,
        };
        let crate_src = generate_crate_with_config(&id, &fx, &cfg);

        assert!(crate_src.main_rs.is_none());
        assert!(crate_src.dsp_rs.is_some());
        assert!(crate_src.cargo_toml.contains("default = []"));
        assert!(crate_src.cargo_toml.contains(r#"crate-type = ["rlib"]"#));
        assert!(
            crate_src
                .cargo_toml
                .contains("workspace = true, default-features = false")
        );
        assert!(!crate_src.cargo_toml.contains("[workspace]"));
        assert!(!crate_src.cargo_toml.contains("[profile.release]"));
        assert!(!crate_src.cargo_toml.contains("gedk-fx-native-ui"));
        assert!(!crate_src.cargo_toml.contains("gedk-fx-gpui-ui"));
        assert!(
            crate_src
                .lib_rs
                .contains("pub fn create_device() -> Box<dyn Device>")
        );
        assert!(
            crate_src
                .lib_rs
                .contains("pub fn create_engine() -> Engine<Fx>")
        );
        assert!(
            crate_src
                .lib_rs
                .contains("const NAME: &'static str = \"Sidechain Duck\";")
        );
        assert!(
            crate_src
                .lib_rs
                .contains("const DESCRIPTION: &'static str = \"Ducks main bus by sidechain\";")
        );
        assert!(crate_src.lib_rs.contains("const RETINA: bool = true;"));
        assert!(
            crate_src
                .lib_rs
                .contains("kind: ParamKind::Toggle, default: 1.0")
        );
        assert!(crate_src.lib_rs.contains("unit: \" dB\""));
        assert!(
            crate_src
                .lib_rs
                .contains("name: \"Sidechain\", channels: 2, is_main: false, optional: true")
        );
        assert!(crate_src.lib_rs.contains("#[cfg(feature = \"clap\")]"));
        assert!(crate_src.lib_rs.contains("#[cfg(feature = \"lv2\")]"));
        assert!(
            crate_src
                .lib_rs
                .contains("#[cfg(feature = \"dynamic-abi\")]")
        );
        assert!(!crate_src.lib_rs.contains("LV2_FIRST_CONTROL_PORT"));
        assert!(!crate_src.lib_rs.contains("LV2_MIDI_PORT"));
        assert!(!crate_src.lib_rs.contains("LV2_LATENCY_PORT"));
    }

    #[test]
    fn dynamic_abi_mode_emits_lean_target() {
        let src = r#"
import { createPlugin, useDsp } from "gedk/std";

function SimpleGain() {
  useDsp((input: SignalBus<2>): SignalBus<2> => input.map((x) => x * 0.5));
  return null;
}

export default createPlugin(SimpleGain, {
  name: "Simple Gain",
  inputs: ["L", "R"],
  outputs: ["L", "R"],
});
"#;
        let (id, fx) = compile_sample("simple_gain.gedk", src);
        let abi_cfg = CrateGenConfig::for_mode(GenerationMode::DynamicAbi, Path::new("/tmp/rt"));
        let abi_crate = generate_crate_with_config(&id, &fx, &abi_cfg);
        assert!(abi_crate.main_rs.is_none());
        assert!(abi_crate.dsp_rs.is_some());
        assert!(
            abi_crate
                .cargo_toml
                .contains(r#"crate-type = ["cdylib", "rlib"]"#)
        );
        assert!(!abi_crate.cargo_toml.contains("nih-plug"));
        assert!(!abi_crate.cargo_toml.contains("standalone-io"));
        assert!(!abi_crate.cargo_toml.contains("gedk-fx-native-ui"));
        assert!(!abi_crate.cargo_toml.contains("gedk-fx-gpui-ui"));
        assert!(abi_crate.lib_rs.contains("export_dynamic_abi!(Fx);"));
    }

    #[test]
    fn rust_panel_wires_gedk_feature_and_ui_crate() {
        let src = r#"
import { createPlugin, useDsp } from "gedk/std";

function RustPanelGain() {
  useDsp((input: SignalBus<2>): SignalBus<2> => input.map((x) => x * 0.5));
  return null;
}

export default createPlugin(RustPanelGain, {
  name: "Rust Panel Gain",
  inputs: ["L", "R"],
  outputs: ["L", "R"],
});
"#;
        let (id, fx) = compile_sample("rust_panel_gain.gedk", src);
        let cfg = CrateGenConfig::for_mode(GenerationMode::PluginBundle, Path::new("/tmp/rt"));
        let crate_src = generate_crate_with_panel(&id, &fx, Some("pub struct Panel;"), &cfg);
        assert!(crate_src.cargo_toml.contains(r#"features = ["gedk"]"#));
        assert!(crate_src.cargo_toml.contains("gedk-fx-ui = "));
        assert!(!crate_src.cargo_toml.contains("gedk-fx-native-ui"));
        assert!(!crate_src.cargo_toml.contains("gedk-fx-gpui-ui"));
        assert!(
            crate_src
                .lib_rs
                .contains("Some(gedk_fx_ui::PanelSpec::of::<panel::Panel>())")
        );
    }

    #[test]
    fn plugin_bundle_default_features_exclude_standalone() {
        let src = r#"
import { createPlugin, useDsp } from "gedk/std";

function BundleGain() {
  useDsp((input: SignalBus<2>): SignalBus<2> => input.map((x) => x * 0.5));
  return null;
}

export default createPlugin(BundleGain, {
  name: "Bundle Gain",
  inputs: ["L", "R"],
  outputs: ["L", "R"],
});
"#;
        let (id, fx) = compile_sample("bundle_gain.gedk", src);
        let cfg = CrateGenConfig::for_mode(GenerationMode::PluginBundle, Path::new("/tmp/rt"));
        let crate_src = generate_crate_with_config(&id, &fx, &cfg);
        let default_line = crate_src
            .cargo_toml
            .lines()
            .find(|l| l.trim_start().starts_with("default ="))
            .expect("default feature line");
        assert_eq!(default_line.trim(), r#"default = ["clap", "lv2"]"#);
        assert!(
            !default_line.contains("standalone"),
            "PluginBundle default features must not include standalone: {default_line}"
        );
        assert!(crate_src.cargo_toml.contains(
            r#"standalone = ["gedk-fx-plugin-runtime/nih-plug", "gedk-fx-plugin-runtime/standalone-io"]"#
        ));
    }
}
