//! Built-in package registry for `gedk/std`, `gedk/std/*`, `gedk/core`, and `gedk/hooks`.
//!
//! Backed directly by the canonical standard library embedded in `gedk-fx-spec`.

pub use gedk_fx_spec::stdlib::StdlibModule as PackageModule;

pub const CORE_SPECIFIER: &str = "gedk/core";
pub const HOOKS_SPECIFIER: &str = "gedk/hooks";
pub const STD_SPECIFIER: &str = "gedk/std";
pub const BUILTIN_MODULE_PREFIX: &str = "@gedk/";
pub const STD_MODULE_PREFIX: &str = "@gedk/std/";

const CORE_MODULE_ID: &str = "@gedk/core/index.gedk";
const HOOKS_MODULE_ID: &str = "@gedk/hooks/index.gedk";
const STD_INDEX_MODULE_ID: &str = "@gedk/std/index.gedk";

const CORE_MODULE_SOURCE: &str = r#"export function fftMagnitude(signal: Signal, opts: FftMagnitudeOptions): SignalBuffer {
  return ringBuffer(signal, opts.size);
}
export function audioTable(_asset: AudioAsset, _frame: Signal, _channel: Signal = 0): Signal {
  return 0;
}
"#;

const HOOKS_MODULE_SOURCE: &str = r#"export * from "gedk/std/hooks";
export function useAudioAsset(_path: string, _opts?: AudioAssetOptions): AudioAsset {
  return { length: 0, sampleRate: 0, channels: 0, __gedkAudioAsset: true };
}
"#;

pub const CORE_INTRINSICS: &[&str] = &[
    "createPlugin",
    "Namespace",
    "host",
    "bus",
    "z1",
    "delay",
    "feedback",
    "rdtable",
    "select",
    "ringBuffer",
    "indexedBuffer",
];

pub const HOOKS_INTRINSICS: &[&str] = &[
    "useParam",
    "useState",
    "useRef",
    "useMemo",
    "useDsp",
    "useMidi",
    "useSignal",
    "useScope",
    "useHostState",
    "usePersistedState",
];

pub const STD_INTRINSICS: &[&str] = &[
    "createPlugin",
    "Namespace",
    "host",
    "bus",
    "z1",
    "delay",
    "feedback",
    "rdtable",
    "select",
    "ringBuffer",
    "indexedBuffer",
    "useParam",
    "useState",
    "useRef",
    "useMemo",
    "useDsp",
    "useMidi",
    "useSignal",
    "useScope",
    "useHostState",
    "usePersistedState",
];

pub const CORE_TYPE_EXPORTS: &[&str] = &[
    "PluginIdentityProps",
    "AudioBusSpec",
    "PluginBuses",
    "PluginProps",
    "CreatePluginOptions",
    "PluginEntry",
    "NamespaceProps",
    "HostContext",
    "HostReport",
    "AudioAsset",
    "AudioAssetOptions",
    "FftMagnitudeOptions",
    "FftWindow",
    "MidiNoteOnEvent",
    "MidiNoteOffEvent",
    "MidiCcEvent",
    "MidiPitchBendEvent",
    "MidiAftertouchEvent",
    "MidiPolyAftertouchEvent",
    "MidiProgramChangeEvent",
    "MidiPerNotePitchBendEvent",
    "MidiPerNoteCcEvent",
    "MidiPerNoteManagementEvent",
    "MidiNoteChokeEvent",
    "MidiOtherEvent",
    "MidiEvent",
    "MidiTransformResult",
];

pub const HOOKS_TYPE_EXPORTS: &[&str] = &[
    "RangeParamInfo",
    "ChoiceParamInfo",
    "ScopeHandle",
    "SignalRef",
    "SubscribeMeterOptions",
    "SubscribeBufferOptions",
    "AudioAsset",
    "AudioAssetOptions",
];

const EXTRA_MODULES: &[PackageModule] = &[
    PackageModule {
        specifier: CORE_SPECIFIER,
        subpath: None,
        id: CORE_MODULE_ID,
        source: CORE_MODULE_SOURCE,
        description: "Core plug-in entry, scoping, host context, and Signal Graph primitives",
    },
    PackageModule {
        specifier: HOOKS_SPECIFIER,
        subpath: None,
        id: HOOKS_MODULE_ID,
        source: HOOKS_MODULE_SOURCE,
        description: "Core runtime hooks and composable DSP hooks",
    },
];

pub fn all_modules() -> impl Iterator<Item = &'static PackageModule> {
    EXTRA_MODULES.iter().chain(gedk_fx_spec::stdlib::MODULES.iter())
}

pub fn is_builtin_package_specifier(specifier: &str) -> bool {
    matches!(specifier, CORE_SPECIFIER | HOOKS_SPECIFIER | STD_SPECIFIER)
        || specifier.starts_with("gedk/core/")
        || specifier.starts_with("gedk/hooks/")
        || specifier.starts_with("gedk/std/")
}

pub fn is_stdlib_specifier(specifier: &str) -> bool {
    specifier == STD_SPECIFIER || specifier.starts_with("gedk/std/")
}

pub fn is_builtin_module_id(id: &str) -> bool {
    id.starts_with(BUILTIN_MODULE_PREFIX)
}

pub fn is_stdlib_module_id(id: &str) -> bool {
    id.starts_with(STD_MODULE_PREFIX)
}

pub fn resolve_specifier(specifier: &str) -> Option<&'static PackageModule> {
    all_modules().find(|m| m.specifier == specifier)
}

pub fn module_by_id(id: &str) -> Option<&'static PackageModule> {
    all_modules().find(|m| m.id == id)
}

pub fn load_by_id(id: &str) -> Option<&'static str> {
    module_by_id(id).map(|m| m.source)
}

pub fn resolve_relative_in_package(
    importer_id: &str,
    specifier: &str,
) -> Option<&'static PackageModule> {
    let after_prefix = importer_id.strip_prefix(BUILTIN_MODULE_PREFIX)?;
    let slash_idx = after_prefix.find('/')?;
    let pkg_prefix = &importer_id[..BUILTIN_MODULE_PREFIX.len() + slash_idx + 1];

    let rel = specifier.strip_prefix("./")?;
    if rel.contains('/') || rel.contains("..") {
        return None;
    }
    let stem = rel.strip_suffix(".gedk").unwrap_or(rel);
    let target_id = format!("{pkg_prefix}{stem}.gedk");
    module_by_id(&target_id)
}

pub fn valid_specifiers_display() -> String {
    all_modules()
        .map(|m| format!("`{}`", m.specifier))
        .collect::<Vec<_>>()
        .join(", ")
}

pub fn intrinsics_for_module_id(module_id: &str) -> Option<(&'static str, &'static [&'static str])> {
    match module_id {
        CORE_MODULE_ID => Some((CORE_SPECIFIER, CORE_INTRINSICS)),
        HOOKS_MODULE_ID => Some((HOOKS_SPECIFIER, HOOKS_INTRINSICS)),
        STD_INDEX_MODULE_ID => Some((STD_SPECIFIER, STD_INTRINSICS)),
        _ => None,
    }
}

pub fn type_exports_for_module_id(module_id: &str) -> &'static [&'static str] {
    match module_id {
        CORE_MODULE_ID => CORE_TYPE_EXPORTS,
        HOOKS_MODULE_ID => HOOKS_TYPE_EXPORTS,
        STD_INDEX_MODULE_ID => CORE_TYPE_EXPORTS,
        _ => &[],
    }
}
