//! Local VST3 and CLAP plug-in host engine for gedk.

pub mod bundle;
mod clap_abi;
mod clap_host;
pub mod crossfade;
pub mod editor;
pub mod engine;
pub mod error;
pub mod graph;
pub mod plugin;
pub mod scheduler;
pub mod session;
pub mod telemetry;
pub mod types;
mod vst3_abi;
mod vst3_host;

pub use bundle::{
    ResolvedBundle, detect_format, discover_bundles, resolve_bundle, standard_plugin_dirs,
};
pub use crossfade::{
    CROSSFADE_SAMPLES, CrossfadeState, CrossfadeTable, PENDING_SLOT_COUNT, PENDING_SLOT_MASK,
    PackedPluginCallCtx, PendingSlotUpdates, advance_fade, copy_sanitized_planar,
    copy_sanitized_planar_f32, finite_or_zero, finite_or_zero_f32, mix_crossfade_planar,
    mix_crossfade_planar_f32,
};
pub use editor::{EditorHandle, EditorSize, ParentWindow, PluginEditor, ResizeCallback, WindowApi};
pub use engine::{
    AtomicMetrics, AudioProcessor, AudioProcessorCore, DummyAudioDriver, DummyBlockOutput,
    EngineCommand, HOST_SCOPE_LEN, HostControl, HostControlExt, RealtimeAudioEngine,
    RetiredResource,
};
pub use error::HostError;
pub use graph::{HostGraph, MultiBusProcessor, NodeId};
pub use plugin::{AudioPluginHandle, LoadedPlugin};
pub use scheduler::{
    AudioDagPool, CcdAffinity, CcdInfo, CpuTopology, DEFAULT_SPIN_ITERS,
    DEFAULT_VCACHE_AGGREGATE_THRESHOLD, DEFAULT_VCACHE_INSTANCE_THRESHOLD, ParallelConfig,
    ParallelPolicy, WorkingSetProfile,
};
pub use gedk_fx_audio::{
    AudioDeviceInfo, AudioDeviceList, AudioError, AudioStreamConfig, MidiCcCallback,
    MidiDeviceInfo, RouterControls, SignalRouter, SignalSource, WavClip, db_to_linear,
    handle_hardware_midi_message, list_audio_devices, list_midi_inputs,
};
pub use gedk_fx_spec::{
    DEFAULT_STABLE_SLOTS, ParamSlotDescriptor, PluginCategory, ReloadResult, SlotBinding,
    SlotReconcileReport, StableSlotTable,
};
pub use session::{
    BuildDiagnostic, BuildState, BuildStatus, DiagnosticSeverity, DriverMode, HostSession,
    MidiCcMapping, SessionEvent,
};
pub use telemetry::{
    DevTelemetryDescriptor, DevTelemetryReader, DisplayBufferDescriptor, MeterProbeDescriptor,
    NativeUiRgbaFrame, SliderParamMap, TelemetryFrame, UiSize,
};
pub use types::{
    AudioPortInfo, HostEvent, IoMetrics, NotePortInfo, ParamGestureKind, ParamInfo,
    PluginDescriptor, PluginFormat, PluginId, PluginOutEvent, TransportInfo, format_fuid_hex,
};
