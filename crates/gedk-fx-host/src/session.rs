//! Stateful host session managing audio drivers, plug-in lifecycle, snapshots, and telemetry.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, mpsc};
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};

use gedk_fx_audio::{
    AudioDeviceList, AudioStreamConfig, MidiCcCallback, MidiDeviceInfo, RouterControls,
    SignalSource, WavClip, list_audio_devices, list_midi_inputs,
};
use gedk_fx_spec::limits::hash_param_id;
use gedk_fx_spec::slots::{
    ParamSlotDescriptor, PluginCategory, SlotReconcileReport, StableSlotTable,
    classify_plugin_category, preserve_param_values,
};

use crate::bundle::{detect_format, discover_bundles};
use crate::crossfade::{CrossfadeState, CrossfadeTable, PENDING_SLOT_COUNT, PendingSlotUpdates};
use crate::engine::{
    DummyAudioDriver, DummyBlockOutput, HostControl, HostControlExt, RealtimeAudioEngine,
};
use crate::error::HostError;
use crate::plugin::LoadedPlugin;
use crate::telemetry::{
    DevTelemetryDescriptor, DevTelemetryReader, NativeUiRgbaFrame, TelemetryFrame,
    load_plugin_with_telemetry,
};
use crate::types::{
    AudioPortInfo, HostEvent, IoMetrics, NotePortInfo, ParamGestureKind, ParamInfo,
    PluginDescriptor, PluginFormat, PluginOutEvent,
};

/// Audio engine backend mode for a host session.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum DriverMode {
    Dummy,
    Realtime,
}

/// Severity of one compiler or build diagnostic.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum DiagnosticSeverity {
    Error,
    Warning,
}

/// Located compiler diagnostic emitted in `build.status` messages.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BuildDiagnostic {
    pub file: Option<String>,
    pub line: Option<u32>,
    pub column: Option<u32>,
    pub message: String,
    pub severity: DiagnosticSeverity,
}

/// Lifecycle state of an incremental `gedk-fx` dev build.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum BuildState {
    #[default]
    Idle,
    Compiling,
    Ready,
    Error,
}

/// Current build state and diagnostics broadcast over WebSocket.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct BuildStatus {
    pub state: BuildState,
    pub effect: Option<String>,
    pub diagnostics: Vec<BuildDiagnostic>,
}

/// Parameter descriptor enriched with live value, optional plain value, slider link, and text.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ParamValueSnapshot {
    #[serde(flatten)]
    pub info: ParamInfo,
    pub slider: Option<u32>,
    pub value: f64,
    pub plain_value: Option<f64>,
    pub text: String,
    #[serde(default)]
    pub choices: Vec<String>,
    #[serde(default)]
    pub scale: Option<String>,
}

/// Host-side binding from one MIDI CC number (`0..=127`) to a plug-in parameter ID.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct MidiCcMapping {
    pub cc: u8,
    pub param_id: u32,
}

/// Complete active plug-in metadata and live parameter state.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PluginInfo {
    pub generation: u64,
    pub descriptor: PluginDescriptor,
    pub audio_inputs: Vec<AudioPortInfo>,
    pub audio_outputs: Vec<AudioPortInfo>,
    pub note_inputs: Vec<NotePortInfo>,
    pub note_outputs: Vec<NotePortInfo>,
    pub latency_samples: u32,
    pub tail_samples: u32,
    pub parameters: Vec<ParamValueSnapshot>,
    pub dev_telemetry: Option<DevTelemetryDescriptor>,
}

/// Authoritative parameter update broadcast as `param.sync`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ParamSyncEvent {
    pub param_id: u32,
    pub index: usize,
    pub slider: Option<u32>,
    pub value: f64,
    pub plain_value: Option<f64>,
    pub text: String,
    pub gesture: Option<ParamGestureKind>,
    pub origin: String,
}

/// Domain event emitted by [`HostSession`] mutations for downstream transports.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum SessionEvent {
    PluginSwapped {
        generation: u64,
        plugin: Option<PluginInfo>,
    },
    ParamSync(ParamSyncEvent),
    BuildStatus(BuildStatus),
    TelemetryInvalidated,
}

/// Input payload for `param.gesture` over WebSocket or HTTP.
#[derive(Debug, Clone, Deserialize)]
pub struct ParamGestureRequest {
    pub kind: ParamGestureKind,
    pub param_id: Option<u32>,
    pub index: Option<usize>,
    pub slider: Option<u32>,
    pub value: Option<f64>,
    pub plain_value: Option<f64>,
    pub origin: Option<String>,
}

/// Input payload for `midi.send` over WebSocket or HTTP.
#[derive(Debug, Clone, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum MidiSendRequest {
    NoteOn {
        #[serde(default)]
        channel: u8,
        key: u8,
        velocity: f32,
    },
    NoteOff {
        #[serde(default)]
        channel: u8,
        key: u8,
        #[serde(default)]
        velocity: f32,
    },
    Cc {
        #[serde(default)]
        channel: u8,
        cc: u8,
        value: f32,
    },
    Raw {
        bytes: [u8; 3],
    },
}

/// Summary metadata for one loaded looping WAV clip.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WavInfo {
    pub name: String,
    pub sample_rate: u32,
    pub frames: usize,
    pub channels: usize,
}

/// Public summary of one saved plug-in state snapshot.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SnapshotSummary {
    pub id: String,
    pub name: String,
    pub plugin_stable_id: String,
    pub created_at_ms: u64,
    pub has_state: bool,
}

#[derive(Debug, Clone)]
struct StoredParam {
    wire_id: u32,
    address: String,
    value: f64,
    min_value: f64,
    max_value: f64,
    plain_value: Option<f64>,
    plain_bounds: Option<(f64, f64)>,
    value_text: Option<String>,
    bounds_text: Option<(String, String)>,
}

#[derive(Debug, Clone)]
struct StoredState {
    format: PluginFormat,
    state_bytes: Vec<u8>,
    params: Vec<StoredParam>,
}

#[derive(Debug, Clone)]
struct StateSnapshot {
    id: String,
    name: String,
    plugin_stable_id: String,
    created_at_ms: u64,
    stored: StoredState,
}

/// A/B slot identifier.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum AbSlot {
    A,
    B,
}

/// Current A/B comparison status.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct AbStatus {
    pub active: AbSlot,
    pub has_a: bool,
    pub has_b: bool,
}

/// Action supported by `POST /api/ab`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AbAction {
    StoreA,
    StoreB,
    RecallA,
    RecallB,
    Toggle,
    CopyAToB,
    CopyBToA,
}

/// Audio configuration update request (`PUT /api/audio/config`).
#[derive(Debug, Clone, Default, Deserialize)]
pub struct AudioConfigPatch {
    pub driver_mode: Option<DriverMode>,
    pub output_device: Option<Option<String>>,
    pub input_device: Option<Option<String>>,
    pub midi_input: Option<Option<String>>,
    pub sample_rate: Option<u32>,
    pub block_size: Option<usize>,
}

/// Bundle entry returned by `POST /api/plugin/scan`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ScannedBundle {
    pub path: PathBuf,
    pub format: PluginFormat,
    pub name: String,
}

/// Snapshot of overall host session state (`GET /api/session`).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SessionOverview {
    pub driver_mode: DriverMode,
    pub sample_rate: f64,
    pub block_size: usize,
    pub audio_config: AudioStreamConfig,
    pub signal: SignalSource,
    pub router: RouterControls,
    pub wav: Option<WavInfo>,
    pub plugin: Option<PluginInfo>,
    pub build_status: BuildStatus,
    pub ab: AbStatus,
    pub snapshot_count: usize,
}

/// Result of one deterministic dummy-driver audio step.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StepAudioResult {
    pub frames: usize,
    pub channels: [Vec<f32>; 2],
    pub metrics: IoMetrics,
    pub out_events: Vec<PluginOutEvent>,
}

enum AudioBackend {
    Dummy(DummyAudioDriver),
    Realtime(RealtimeAudioEngine),
}

impl AudioBackend {
    fn mode(&self) -> DriverMode {
        match self {
            AudioBackend::Dummy(_) => DriverMode::Dummy,
            AudioBackend::Realtime(_) => DriverMode::Realtime,
        }
    }

    fn control(&self) -> &HostControl {
        match self {
            AudioBackend::Dummy(d) => d.control(),
            AudioBackend::Realtime(r) => r.control(),
        }
    }

    fn control_mut(&mut self) -> &mut HostControl {
        match self {
            AudioBackend::Dummy(d) => d.control_mut(),
            AudioBackend::Realtime(r) => r.control_mut(),
        }
    }
}

/// Cohesive in-memory store for saved snapshots and A/B comparison slots.
struct PresetBank {
    snapshots: Vec<StateSnapshot>,
    next_snapshot_id: u64,
    slot_a: Option<StoredState>,
    slot_b: Option<StoredState>,
    active_ab: AbSlot,
}

impl Default for PresetBank {
    fn default() -> Self {
        Self {
            snapshots: Vec::new(),
            next_snapshot_id: 1,
            slot_a: None,
            slot_b: None,
            active_ab: AbSlot::A,
        }
    }
}

impl PresetBank {
    fn snapshot_count(&self) -> usize {
        self.snapshots.len()
    }

    fn list_snapshots(&self) -> Vec<SnapshotSummary> {
        self.snapshots.iter().map(snapshot_summary).collect()
    }

    fn save_snapshot(
        &mut self,
        name: String,
        plugin_stable_id: String,
        stored: StoredState,
    ) -> SnapshotSummary {
        let id = format!("snap-{}", self.next_snapshot_id);
        self.next_snapshot_id += 1;
        let snap = StateSnapshot {
            id,
            name,
            plugin_stable_id,
            created_at_ms: now_ms(),
            stored,
        };
        let summary = snapshot_summary(&snap);
        self.snapshots.push(snap);
        summary
    }

    fn rename_snapshot(&mut self, id: &str, name: String) -> Result<SnapshotSummary, HostError> {
        let snap = self
            .snapshots
            .iter_mut()
            .find(|s| s.id == id)
            .ok_or_else(|| HostError::StateFailed(format!("snapshot `{id}` not found")))?;
        snap.name = name;
        Ok(snapshot_summary(snap))
    }

    fn delete_snapshot(&mut self, id: &str) -> Result<(), HostError> {
        let pos = self
            .snapshots
            .iter()
            .position(|s| s.id == id)
            .ok_or_else(|| HostError::StateFailed(format!("snapshot `{id}` not found")))?;
        self.snapshots.remove(pos);
        Ok(())
    }

    fn get_snapshot(&self, id: &str) -> Result<(SnapshotSummary, StoredState), HostError> {
        self.snapshots
            .iter()
            .find(|s| s.id == id)
            .map(|s| (snapshot_summary(s), s.stored.clone()))
            .ok_or_else(|| HostError::StateFailed(format!("snapshot `{id}` not found")))
    }

    fn ab_status(&self) -> AbStatus {
        AbStatus {
            active: self.active_ab,
            has_a: self.slot_a.is_some(),
            has_b: self.slot_b.is_some(),
        }
    }

    fn clear_ab(&mut self) {
        self.slot_a = None;
        self.slot_b = None;
        self.active_ab = AbSlot::A;
    }

    fn apply_ab_action(
        &mut self,
        action: AbAction,
        capture_active: impl FnOnce() -> Result<StoredState, HostError>,
    ) -> Result<Option<StoredState>, HostError> {
        match action {
            AbAction::StoreA => {
                self.slot_a = Some(capture_active()?);
                self.active_ab = AbSlot::A;
                Ok(None)
            }
            AbAction::StoreB => {
                self.slot_b = Some(capture_active()?);
                self.active_ab = AbSlot::B;
                Ok(None)
            }
            AbAction::RecallA => {
                let stored = self
                    .slot_a
                    .clone()
                    .ok_or_else(|| HostError::StateFailed("A slot is empty".into()))?;
                self.active_ab = AbSlot::A;
                Ok(Some(stored))
            }
            AbAction::RecallB => {
                let stored = self
                    .slot_b
                    .clone()
                    .ok_or_else(|| HostError::StateFailed("B slot is empty".into()))?;
                self.active_ab = AbSlot::B;
                Ok(Some(stored))
            }
            AbAction::Toggle => {
                let current = capture_active()?;
                match self.active_ab {
                    AbSlot::A => {
                        self.slot_a = Some(current);
                        if let Some(b) = self.slot_b.clone() {
                            self.active_ab = AbSlot::B;
                            Ok(Some(b))
                        } else {
                            self.slot_b = self.slot_a.clone();
                            self.active_ab = AbSlot::B;
                            Ok(None)
                        }
                    }
                    AbSlot::B => {
                        self.slot_b = Some(current);
                        if let Some(a) = self.slot_a.clone() {
                            self.active_ab = AbSlot::A;
                            Ok(Some(a))
                        } else {
                            self.slot_a = self.slot_b.clone();
                            self.active_ab = AbSlot::A;
                            Ok(None)
                        }
                    }
                }
            }
            AbAction::CopyAToB => {
                let stored = self
                    .slot_a
                    .clone()
                    .ok_or_else(|| HostError::StateFailed("A slot is empty".into()))?;
                self.slot_b = Some(stored);
                Ok(None)
            }
            AbAction::CopyBToA => {
                let stored = self
                    .slot_b
                    .clone()
                    .ok_or_else(|| HostError::StateFailed("B slot is empty".into()))?;
                self.slot_a = Some(stored);
                Ok(None)
            }
        }
    }
}

/// Cohesive store for host MIDI CC mappings and the lock-free hardware CC queue.
struct MidiCcBank {
    mappings: HashMap<u8, u32>,
    hw_tx: mpsc::SyncSender<(u8, f64)>,
    hw_rx: mpsc::Receiver<(u8, f64)>,
}

impl MidiCcBank {
    fn new() -> Self {
        let (hw_tx, hw_rx) = mpsc::sync_channel(HW_MIDI_CC_QUEUE_CAP);
        Self {
            mappings: HashMap::new(),
            hw_tx,
            hw_rx,
        }
    }

    fn hardware_callback(&self) -> MidiCcCallback {
        make_midi_cc_callback(self.hw_tx.clone())
    }

    fn list(&self) -> Vec<MidiCcMapping> {
        let mut out: Vec<MidiCcMapping> = self
            .mappings
            .iter()
            .map(|(&cc, &param_id)| MidiCcMapping { cc, param_id })
            .collect();
        out.sort_by_key(|m| m.cc);
        out
    }

    fn set(&mut self, cc: u8, param_id: u32) -> MidiCcMapping {
        let cc_key = cc & 0x7F;
        self.mappings.insert(cc_key, param_id);
        MidiCcMapping {
            cc: cc_key,
            param_id,
        }
    }

    fn delete(&mut self, cc: u8) {
        self.mappings.remove(&(cc & 0x7F));
    }

    fn clear(&mut self) {
        self.mappings.clear();
    }

    fn param_for_cc(&self, cc: u8) -> Option<u32> {
        self.mappings.get(&(cc & 0x7F)).copied()
    }

    fn try_recv_hardware(&mut self) -> Option<(u8, f64)> {
        self.hw_rx.try_recv().ok()
    }
}

#[derive(Default)]
struct TelemetryScratch {
    seq: u64,
    meters: Vec<f32>,
    display_f64: Vec<f64>,
    display_f32: Vec<Vec<f32>>,
    scope: Vec<f32>,
}

/// Default stable automation slot capacity for [`HostSession`].
const DEFAULT_HOST_STABLE_SLOTS: usize = 64;

/// Single-threaded host session owning the audio backend, active plug-in, and snapshots.
pub struct HostSession {
    backend: AudioBackend,
    audio_config: AudioStreamConfig,
    signal: SignalSource,
    router: RouterControls,
    wav_clip: Option<WavClip>,
    wav_info: Option<WavInfo>,
    telemetry: Option<DevTelemetryReader>,
    plugin_generation: u64,
    build_status: BuildStatus,
    presets: PresetBank,
    telemetry_scratch: TelemetryScratch,
    midi_cc: MidiCcBank,
    stable_slots: StableSlotTable,
    last_slot_report: Option<SlotReconcileReport>,
    pending_slot_updates: PendingSlotUpdates,
    crossfade_table: CrossfadeTable,
    crossfade_state: CrossfadeState,
    pending_events: Vec<SessionEvent>,
}

const HW_MIDI_CC_QUEUE_CAP: usize = 512;

fn make_midi_cc_callback(tx: mpsc::SyncSender<(u8, f64)>) -> MidiCcCallback {
    Arc::new(move |cc: u8, norm_val: f64| {
        let _ = tx.try_send((cc, norm_val));
    })
}

impl HostSession {
    pub fn new(
        driver_mode: DriverMode,
        sample_rate: f64,
        block_size: usize,
    ) -> Result<Self, HostError> {
        let block = block_size.clamp(16, 4096);
        let sr = sample_rate.max(8_000.0);
        let audio_config = AudioStreamConfig {
            sample_rate: Some(sr.round() as u32),
            block_size: block,
            ..AudioStreamConfig::default()
        };
        let midi_cc = MidiCcBank::new();
        let cc_cb = midi_cc.hardware_callback();
        let backend = match driver_mode {
            DriverMode::Dummy => AudioBackend::Dummy(DummyAudioDriver::new(sr, block)),
            DriverMode::Realtime => {
                AudioBackend::Realtime(RealtimeAudioEngine::start_with_midi_cc_callback(
                    audio_config.clone(),
                    Some(cc_cb),
                )?)
            }
        };
        Ok(Self {
            backend,
            audio_config,
            signal: SignalSource::Silence,
            router: RouterControls::default(),
            wav_clip: None,
            wav_info: None,
            telemetry: None,
            plugin_generation: 0,
            build_status: BuildStatus::default(),
            presets: PresetBank::default(),
            telemetry_scratch: TelemetryScratch::default(),
            midi_cc,
            stable_slots: StableSlotTable::with_capacity(DEFAULT_HOST_STABLE_SLOTS),
            last_slot_report: None,
            pending_slot_updates: PendingSlotUpdates::new(),
            crossfade_table: CrossfadeTable::new(),
            crossfade_state: CrossfadeState::idle(),
            pending_events: Vec::new(),
        })
    }

    /// Returns the session's IFC-26 stable automation slot table.
    pub fn stable_slots(&self) -> &StableSlotTable {
        &self.stable_slots
    }

    /// Returns the fixed-size 12-slot zero-allocation pending parameter update bitmask queue.
    pub fn pending_slot_updates(&self) -> &PendingSlotUpdates {
        &self.pending_slot_updates
    }

    /// Returns a mutable reference to the 12-slot zero-allocation pending parameter update queue.
    pub fn pending_slot_updates_mut(&mut self) -> &mut PendingSlotUpdates {
        &mut self.pending_slot_updates
    }

    /// Returns the precomputed 64-sample equal-power crossfade table.
    pub fn crossfade_table(&self) -> &CrossfadeTable {
        &self.crossfade_table
    }

    /// Returns the active 64-sample equal-power crossfade cursor state.
    pub fn crossfade_state(&self) -> &CrossfadeState {
        &self.crossfade_state
    }

    /// Returns a mutable reference to the active 64-sample equal-power crossfade cursor state.
    pub fn crossfade_state_mut(&mut self) -> &mut CrossfadeState {
        &mut self.crossfade_state
    }

    /// Returns the reconciliation report from the most recent slot reconstruction, if any.
    pub fn last_slot_reconcile_report(&self) -> Option<SlotReconcileReport> {
        self.last_slot_report
    }

    /// Configures the capacity `K` of the session's stable automation slot table.
    ///
    /// Existing bindings in `0..capacity` stay pinned. When a plug-in is currently loaded, the
    /// table is immediately reconciled against its parameters so newly opened slots bind
    /// deterministically.
    pub fn set_stable_slot_capacity(&mut self, capacity: usize) {
        self.stable_slots.resize_capacity(capacity);
        if let Some(plugin) = self.backend.control().active_plugin() {
            let descs = build_param_slot_descriptors(plugin.parameters());
            self.last_slot_report = Some(self.stable_slots.reconstruct(&descs));
        }
    }

    /// Classifies the currently active plug-in using the IFC-26 3-tier Effect/Instrument classifier.
    pub fn active_plugin_category(&self) -> Option<PluginCategory> {
        let plugin = self.backend.control().active_plugin()?;
        let desc = plugin.descriptor();
        let explicit = if desc
            .features
            .iter()
            .any(|f| f.eq_ignore_ascii_case("instrument") || f.eq_ignore_ascii_case("synthesizer"))
        {
            Some(PluginCategory::Instrument)
        } else if desc
            .features
            .iter()
            .any(|f| f.eq_ignore_ascii_case("audio-effect"))
        {
            Some(PluginCategory::Effect)
        } else {
            None
        };
        let num_inputs: usize = plugin
            .audio_inputs()
            .iter()
            .map(|p| p.channel_count as usize)
            .sum();
        Some(classify_plugin_category(explicit, &desc.name, num_inputs))
    }

    /// Drains and returns all domain events recorded since the previous drain.
    pub fn drain_events(&mut self) -> Vec<SessionEvent> {
        std::mem::take(&mut self.pending_events)
    }

    fn record_plugin_swapped(&mut self, plugin: Option<PluginInfo>) {
        self.pending_events.push(SessionEvent::PluginSwapped {
            generation: self.plugin_generation,
            plugin,
        });
        self.pending_events.push(SessionEvent::TelemetryInvalidated);
    }

    fn record_param_syncs(&mut self, syncs: &[ParamSyncEvent]) {
        for sync in syncs {
            self.pending_events
                .push(SessionEvent::ParamSync(sync.clone()));
        }
    }

    /// Returns a thread-safe callback that enqueues incoming hardware MIDI CC messages
    /// for parameter mapping and `param.sync` broadcast.
    pub fn hardware_midi_cc_callback(&self) -> MidiCcCallback {
        self.midi_cc.hardware_callback()
    }

    pub fn driver_mode(&self) -> DriverMode {
        self.backend.mode()
    }

    pub fn sample_rate(&self) -> f64 {
        self.backend.control().sample_rate()
    }

    pub fn block_size(&self) -> usize {
        self.backend.control().max_block_size()
    }

    pub fn overview(&self) -> SessionOverview {
        SessionOverview {
            driver_mode: self.driver_mode(),
            sample_rate: self.sample_rate(),
            block_size: self.block_size(),
            audio_config: self.audio_config.clone(),
            signal: self.signal.clone(),
            router: self.router,
            wav: self.wav_info.clone(),
            plugin: self.plugin_info(),
            build_status: self.build_status.clone(),
            ab: self.ab_status(),
            snapshot_count: self.presets.snapshot_count(),
        }
    }

    pub fn list_devices(&self) -> (AudioDeviceList, Vec<MidiDeviceInfo>) {
        (list_audio_devices(), list_midi_inputs())
    }

    pub fn configure_audio(
        &mut self,
        patch: AudioConfigPatch,
    ) -> Result<SessionOverview, HostError> {
        let target_mode = patch.driver_mode.unwrap_or_else(|| self.driver_mode());
        if let Some(out) = patch.output_device {
            self.audio_config.output_device = out;
        }
        if let Some(inp) = patch.input_device {
            self.audio_config.input_device = inp;
        }
        if let Some(midi) = patch.midi_input {
            self.audio_config.midi_input = midi;
        }
        if let Some(sr) = patch.sample_rate {
            self.audio_config.sample_rate = Some(sr.max(8_000));
        }
        if let Some(bs) = patch.block_size {
            self.audio_config.block_size = bs.clamp(16, 4096);
        }

        // Preserve loaded plug-in bundle & state across audio driver reconfigurations.
        let active_bundle = self.backend.control().active_plugin().map(|p| {
            let desc = p.descriptor().clone();
            let stored = capture_stored_state(p, self.telemetry.as_ref());
            (desc.bundle_path, desc.format, stored)
        });

        let sr = f64::from(self.audio_config.sample_rate.unwrap_or(48_000));
        let bs = self.audio_config.block_size;
        let cc_cb = self.hardware_midi_cc_callback();
        let mut next_backend = match target_mode {
            DriverMode::Dummy => AudioBackend::Dummy(DummyAudioDriver::new(sr, bs)),
            DriverMode::Realtime => {
                AudioBackend::Realtime(RealtimeAudioEngine::start_with_midi_cc_callback(
                    self.audio_config.clone(),
                    Some(cc_cb),
                )?)
            }
        };
        next_backend.control_mut().set_signal(self.signal.clone())?;
        next_backend.control_mut().set_router(self.router)?;
        if let Some(clip) = self.wav_clip.clone() {
            next_backend.control_mut().set_wav_clip(Some(clip))?;
        }
        let had_active_bundle = active_bundle.is_some();
        let (reloaded_telemetry, reloaded_slot_descs) =
            if let Some((path, format, stored)) = active_bundle {
                let (mut plugin, reader) = load_plugin_with_telemetry(&path, Some(format))?;
                plugin.activate(
                    next_backend.control().sample_rate(),
                    next_backend.control().max_block_size(),
                )?;
                let restored_params = restore_stored_state(&mut plugin, reader.as_ref(), &stored);
                let slot_descs = build_param_slot_descriptors(plugin.parameters());
                next_backend.control_mut().swap_activated_plugin(plugin)?;
                for (param_id, value) in restored_params {
                    let _ = next_backend
                        .control_mut()
                        .send_event(HostEvent::ParamValue {
                            param_id,
                            value,
                            sample_offset: 0,
                        });
                }
                (reader, Some(slot_descs))
            } else {
                (None, None)
            };

        self.backend = next_backend;
        self.telemetry = reloaded_telemetry;
        if let Some(slot_descs) = reloaded_slot_descs {
            self.last_slot_report = Some(self.stable_slots.reconstruct(&slot_descs));
        }

        if had_active_bundle {
            self.plugin_generation += 1;
            let info = self.plugin_info();
            self.record_plugin_swapped(info);
        }

        Ok(self.overview())
    }

    pub fn set_signal(&mut self, source: SignalSource) -> Result<SignalSource, HostError> {
        self.backend.control_mut().set_signal(source.clone())?;
        self.signal = source.clone();
        Ok(source)
    }

    pub fn set_router(&mut self, controls: RouterControls) -> Result<RouterControls, HostError> {
        let clamped = RouterControls {
            input_gain_db: controls.input_gain_db,
            output_trim_db: controls.output_trim_db,
            wet_dry_mix: controls.wet_dry_mix.clamp(0.0, 1.0),
            bypass: controls.bypass,
        };
        self.backend.control_mut().set_router(clamped)?;
        self.router = clamped;
        Ok(clamped)
    }

    pub fn load_wav_bytes(&mut self, name: String, bytes: &[u8]) -> Result<WavInfo, HostError> {
        let clip = WavClip::decode_bytes(bytes)?;
        self.install_wav_clip(name, clip)
    }

    pub fn load_wav_file(&mut self, path: &Path) -> Result<WavInfo, HostError> {
        let clip = WavClip::load_file(path)?;
        let name = path
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or("clip.wav")
            .to_string();
        self.install_wav_clip(name, clip)
    }

    fn install_wav_clip(&mut self, name: String, clip: WavClip) -> Result<WavInfo, HostError> {
        let info = WavInfo {
            name,
            sample_rate: clip.sample_rate,
            frames: clip.frames(),
            channels: clip.source_channels,
        };
        self.backend
            .control_mut()
            .set_wav_clip(Some(clip.clone()))?;
        self.wav_clip = Some(clip);
        self.wav_info = Some(info.clone());
        Ok(info)
    }

    pub fn step_audio(
        &mut self,
        frames: usize,
        input: Option<[Vec<f32>; 2]>,
    ) -> Result<(StepAudioResult, Vec<ParamSyncEvent>), HostError> {
        let frames = frames.clamp(1, 65_536);
        let output: DummyBlockOutput = match &mut self.backend {
            AudioBackend::Dummy(driver) => match &input {
                Some([l, r]) => driver.step_block(Some(&[l.as_slice(), r.as_slice()]), frames)?,
                None => driver.step_block(None, frames)?,
            },
            AudioBackend::Realtime(_) => {
                return Err(HostError::ProcessFailed(
                    "audio step endpoint requires dummy driver mode".into(),
                ));
            }
        };
        let mut out_events = output.out_events;
        out_events.extend(self.backend.control_mut().poll_plugin_events());
        let mut syncs = self.sync_events_from_out_events(&out_events);
        self.record_param_syncs(&syncs);
        syncs.extend(self.drain_hardware_midi_cc());
        self.pending_events.push(SessionEvent::TelemetryInvalidated);
        Ok((
            StepAudioResult {
                frames,
                channels: output.channels,
                metrics: output.metrics,
                out_events,
            },
            syncs,
        ))
    }

    pub fn poll_out_events(&mut self) -> Vec<ParamSyncEvent> {
        let out_events = self.backend.control_mut().poll_plugin_events();
        let mut syncs = self.sync_events_from_out_events(&out_events);
        self.record_param_syncs(&syncs);
        syncs.extend(self.drain_hardware_midi_cc());
        syncs
    }

    /// Applies queued hardware MIDI CC updates against the active CC mapping table.
    pub fn drain_hardware_midi_cc(&mut self) -> Vec<ParamSyncEvent> {
        let mut syncs = Vec::new();
        while let Some((cc, norm_val)) = self.midi_cc.try_recv_hardware() {
            if let Some(sync) = self.apply_mapped_midi_cc(cc, norm_val) {
                syncs.push(sync);
            }
        }
        syncs
    }

    fn sync_events_from_out_events(&self, events: &[PluginOutEvent]) -> Vec<ParamSyncEvent> {
        let mut out = Vec::new();
        let Some(plugin) = self.backend.control().active_plugin() else {
            return out;
        };
        for &ev in events {
            match ev {
                PluginOutEvent::GestureBegin(param_id) => {
                    if let Some(sync) = self.build_param_sync(
                        plugin,
                        param_id,
                        None,
                        Some(ParamGestureKind::Begin),
                        "plugin",
                    ) {
                        out.push(sync);
                    }
                }
                PluginOutEvent::ParamValue { param_id, value } => {
                    if let Some(sync) = self.build_param_sync(
                        plugin,
                        param_id,
                        Some(value),
                        Some(ParamGestureKind::Change),
                        "plugin",
                    ) {
                        out.push(sync);
                    }
                }
                PluginOutEvent::GestureEnd(param_id) => {
                    if let Some(sync) = self.build_param_sync(
                        plugin,
                        param_id,
                        None,
                        Some(ParamGestureKind::End),
                        "plugin",
                    ) {
                        out.push(sync);
                    }
                }
            }
        }
        out
    }

    pub fn load_plugin(
        &mut self,
        path: &Path,
        format: Option<PluginFormat>,
    ) -> Result<PluginInfo, HostError> {
        let (mut plugin, reader) = load_plugin_with_telemetry(path, format)?;
        plugin.activate(self.sample_rate(), self.block_size())?;
        let slot_descs = build_param_slot_descriptors(plugin.parameters());
        self.backend.control_mut().swap_activated_plugin(plugin)?;
        self.telemetry = reader;
        self.stable_slots.clear();
        self.pending_slot_updates.clear();
        self.crossfade_state = CrossfadeState::idle();
        self.last_slot_report = Some(self.stable_slots.reconstruct(&slot_descs));
        self.plugin_generation += 1;
        self.presets.clear_ab();
        self.midi_cc.clear();
        let info = self
            .plugin_info()
            .ok_or_else(|| HostError::InitFailed("plug-in missing after load".into()))?;
        self.record_plugin_swapped(Some(info.clone()));
        Ok(info)
    }

    pub fn hot_swap_plugin(
        &mut self,
        path: &Path,
        format: Option<PluginFormat>,
    ) -> Result<PluginInfo, HostError> {
        let captured = self
            .backend
            .control()
            .active_plugin()
            .map(|p| capture_stored_state(p, self.telemetry.as_ref()));
        let (mut plugin, reader) = load_plugin_with_telemetry(path, format)?;
        plugin.activate(self.sample_rate(), self.block_size())?;
        let restored_params = if let Some(stored) = &captured {
            restore_stored_state(&mut plugin, reader.as_ref(), stored)
        } else {
            Vec::new()
        };
        let slot_descs = build_param_slot_descriptors(plugin.parameters());
        let prev_gen = self.plugin_generation;
        let use_crossfade = captured.is_some() && prev_gen > 0;
        if use_crossfade {
            self.backend
                .control_mut()
                .swap_activated_plugin_crossfaded(plugin)?;
        } else {
            self.backend.control_mut().swap_activated_plugin(plugin)?;
        }
        for (param_id, value) in restored_params {
            let _ = self
                .backend
                .control_mut()
                .send_event(HostEvent::ParamValue {
                    param_id,
                    value,
                    sample_offset: 0,
                });
        }
        self.telemetry = reader;
        self.last_slot_report = Some(self.stable_slots.reconstruct(&slot_descs));
        self.pending_slot_updates.clear();
        if use_crossfade {
            self.crossfade_state.begin(prev_gen);
        } else {
            self.crossfade_state = CrossfadeState::idle();
        }
        self.plugin_generation += 1;
        let info = self
            .plugin_info()
            .ok_or_else(|| HostError::InitFailed("plug-in missing after hot-swap".into()))?;
        self.record_plugin_swapped(Some(info.clone()));
        Ok(info)
    }

    pub fn unload_plugin(&mut self) -> Result<(), HostError> {
        self.backend.control_mut().swap_plugin(None)?;
        self.telemetry = None;
        self.stable_slots.clear();
        self.pending_slot_updates.clear();
        self.crossfade_state = CrossfadeState::idle();
        self.last_slot_report = None;
        self.plugin_generation += 1;
        self.presets.clear_ab();
        self.midi_cc.clear();
        self.record_plugin_swapped(None);
        Ok(())
    }

    pub fn scan_directories(&self, directories: &[PathBuf]) -> Vec<ScannedBundle> {
        let mut out = Vec::new();
        for dir in directories {
            for path in discover_bundles(dir) {
                if let Some(format) = detect_format(&path) {
                    let name = path
                        .file_stem()
                        .and_then(|s| s.to_str())
                        .unwrap_or("plugin")
                        .to_string();
                    out.push(ScannedBundle { path, format, name });
                }
            }
        }
        out
    }

    pub fn plugin_generation(&self) -> u64 {
        self.plugin_generation
    }

    pub fn plugin_info(&self) -> Option<PluginInfo> {
        let plugin = self.backend.control().active_plugin()?;
        let parameters = plugin
            .parameters()
            .iter()
            .map(|p| {
                let value = plugin.get_param(p.id).unwrap_or(p.default_value);
                let text = plugin
                    .value_to_text(p.id, value)
                    .unwrap_or_else(|_| format!("{value:.3}"));
                let slider_map = self
                    .telemetry
                    .as_ref()
                    .and_then(|t| t.slider_for_index(p.index));
                let slider = slider_map.map(|s| s.slider);
                let plain_value = self
                    .telemetry
                    .as_ref()
                    .and_then(|t| t.normalized_to_plain(p.index, value));
                let scale = slider_map.map(|s| s.scale.clone());
                let choices = if let Some(s) = slider_map {
                    s.choices.clone()
                } else if (p.is_enum || p.is_stepped) && p.step_count > 1 && p.step_count <= 32 {
                    let steps = p.step_count as usize;
                    let span = p.max_value - p.min_value;
                    (0..=steps)
                        .map(|i| {
                            let v = p.min_value + span * (i as f64) / (steps as f64);
                            plugin
                                .value_to_text(p.id, v)
                                .unwrap_or_else(|_| format!("{i}"))
                        })
                        .collect()
                } else {
                    Vec::new()
                };
                let mut info = p.clone();
                if info.unit.is_empty()
                    && let Some(s) = slider_map
                    && !s.unit.is_empty()
                {
                    info.unit = s.unit.clone();
                }
                ParamValueSnapshot {
                    info,
                    slider,
                    value,
                    plain_value,
                    text,
                    choices,
                    scale,
                }
            })
            .collect();
        Some(PluginInfo {
            generation: self.plugin_generation,
            descriptor: plugin.descriptor().clone(),
            audio_inputs: plugin.audio_inputs().to_vec(),
            audio_outputs: plugin.audio_outputs().to_vec(),
            note_inputs: plugin.note_inputs().to_vec(),
            note_outputs: plugin.note_outputs().to_vec(),
            latency_samples: plugin.latency_samples(),
            tail_samples: plugin.tail_samples(),
            parameters,
            dev_telemetry: self.telemetry.as_ref().map(|t| t.descriptor().clone()),
        })
    }

    pub fn save_raw_state(&self) -> Result<Vec<u8>, HostError> {
        let plugin = self
            .backend
            .control()
            .active_plugin()
            .ok_or_else(|| HostError::StateFailed("no active plug-in loaded".into()))?;
        plugin.save_state()
    }

    pub fn apply_param_gesture(
        &mut self,
        req: ParamGestureRequest,
    ) -> Result<ParamSyncEvent, HostError> {
        let (param_id, index, min_v, max_v, current_v) = {
            let plugin =
                self.backend.control().active_plugin().ok_or_else(|| {
                    HostError::InvalidParameter("no active plug-in loaded".into())
                })?;
            let param = self.resolve_param(plugin, req.param_id, req.index, req.slider)?;
            let current = plugin.get_param(param.id).unwrap_or(param.default_value);
            (
                param.id,
                param.index,
                param.min_value,
                param.max_value,
                current,
            )
        };

        let target_norm = if let Some(v) = req.value {
            v
        } else if let Some(plain) = req.plain_value {
            if let Some(norm) = self
                .telemetry
                .as_ref()
                .and_then(|t| t.plain_to_normalized(index, plain))
            {
                norm
            } else if let Some(plugin) = self.backend.control().active_plugin() {
                plugin
                    .text_to_value(param_id, &format!("{plain}"))
                    .unwrap_or(plain)
            } else {
                plain
            }
        } else {
            current_v
        };
        let clamped = if min_v <= max_v {
            target_norm.clamp(min_v, max_v)
        } else {
            target_norm
        };

        self.backend
            .control_mut()
            .send_event(HostEvent::ParamGesture {
                kind: req.kind,
                param_id,
                value: clamped,
                sample_offset: 0,
            })?;

        let driver_mode = self.driver_mode();
        if req.kind == ParamGestureKind::Change
            && let Some(plugin) = self.backend.control_mut().active_plugin_mut()
            && should_sync_control_param(driver_mode, plugin.descriptor().format)
        {
            let _ = plugin.set_param(param_id, clamped);
        }
        if req.kind == ParamGestureKind::Change
            && let Some(binding) = self.stable_slots.slot_for_param_index(index)
            && binding.slot < PENDING_SLOT_COUNT
        {
            self.pending_slot_updates.queue(binding.slot, clamped);
        }

        let origin = req.origin.unwrap_or_else(|| "client".to_string());
        let plugin = self
            .backend
            .control()
            .active_plugin()
            .ok_or_else(|| HostError::InvalidParameter("no active plug-in loaded".into()))?;
        let sync = self
            .build_param_sync(plugin, param_id, Some(clamped), Some(req.kind), &origin)
            .ok_or_else(|| HostError::InvalidParameter(format!("unknown parameter {param_id}")))?;
        self.pending_events
            .push(SessionEvent::ParamSync(sync.clone()));
        Ok(sync)
    }

    pub fn list_midi_mappings(&self) -> Vec<MidiCcMapping> {
        self.midi_cc.list()
    }

    pub fn set_midi_mapping(&mut self, cc: u8, param_id: u32) -> Result<MidiCcMapping, HostError> {
        let plugin = self
            .backend
            .control()
            .active_plugin()
            .ok_or_else(|| HostError::InvalidParameter("no active plug-in loaded".into()))?;
        if !plugin.parameters().iter().any(|p| p.id == param_id) {
            return Err(HostError::InvalidParameter(format!(
                "parameter id {param_id} not found"
            )));
        }
        Ok(self.midi_cc.set(cc, param_id))
    }

    pub fn delete_midi_mapping(&mut self, cc: u8) {
        self.midi_cc.delete(cc);
    }

    pub fn send_midi(&mut self, req: MidiSendRequest) -> Result<Vec<ParamSyncEvent>, HostError> {
        let cc_update: Option<(u8, f64)> = match &req {
            MidiSendRequest::Cc { cc, value, .. } => {
                Some((*cc & 0x7F, f64::from(value.clamp(0.0, 1.0))))
            }
            MidiSendRequest::Raw { bytes } if (bytes[0] & 0xF0) == 0xB0 => {
                Some((bytes[1] & 0x7F, f64::from(bytes[2] & 0x7F) / 127.0))
            }
            _ => None,
        };
        let ev = match req {
            MidiSendRequest::NoteOn {
                channel,
                key,
                velocity,
            } => HostEvent::NoteOn {
                channel: channel & 0x0F,
                key: key & 0x7F,
                velocity: velocity.clamp(0.0, 1.0),
                sample_offset: 0,
            },
            MidiSendRequest::NoteOff {
                channel,
                key,
                velocity,
            } => HostEvent::NoteOff {
                channel: channel & 0x0F,
                key: key & 0x7F,
                velocity: velocity.clamp(0.0, 1.0),
                sample_offset: 0,
            },
            MidiSendRequest::Cc { channel, cc, value } => HostEvent::MidiCc {
                channel: channel & 0x0F,
                cc: cc & 0x7F,
                value: value.clamp(0.0, 1.0),
                sample_offset: 0,
            },
            MidiSendRequest::Raw { bytes } => HostEvent::MidiRaw {
                data: bytes,
                sample_offset: 0,
            },
        };
        self.backend.control_mut().send_event(ev)?;

        let mut syncs = Vec::new();
        if let Some((cc_num, norm_val)) = cc_update
            && let Some(sync) = self.apply_mapped_midi_cc(cc_num, norm_val)
        {
            syncs.push(sync);
        }
        Ok(syncs)
    }

    fn apply_mapped_midi_cc(&mut self, cc_num: u8, norm_val: f64) -> Option<ParamSyncEvent> {
        let param_id = self.midi_cc.param_for_cc(cc_num)?;
        let param_info = self
            .backend
            .control()
            .active_plugin()
            .and_then(|p| p.parameters().iter().find(|info| info.id == param_id))
            .cloned()?;
        let mapped_val = param_info.min_value
            + (param_info.max_value - param_info.min_value) * norm_val.clamp(0.0, 1.0);
        self.apply_param_gesture(ParamGestureRequest {
            kind: ParamGestureKind::Change,
            param_id: Some(param_id),
            index: None,
            slider: None,
            value: Some(mapped_val),
            plain_value: None,
            origin: Some("midi-cc".to_string()),
        })
        .ok()
    }

    pub fn render_native_frame(&self, scale: f64) -> Option<NativeUiRgbaFrame> {
        let reader = self.telemetry.as_ref()?;
        reader.render_rgba(scale)
    }

    pub fn build_status(&self) -> &BuildStatus {
        &self.build_status
    }

    pub fn set_build_status(&mut self, status: BuildStatus) -> BuildStatus {
        self.build_status = status.clone();
        self.pending_events
            .push(SessionEvent::BuildStatus(status.clone()));
        status
    }

    pub fn list_snapshots(&self) -> Vec<SnapshotSummary> {
        self.presets.list_snapshots()
    }

    pub fn save_snapshot(&mut self, name: String) -> Result<SnapshotSummary, HostError> {
        let plugin = self
            .backend
            .control()
            .active_plugin()
            .ok_or_else(|| HostError::StateFailed("no active plug-in loaded".into()))?;
        let stored = capture_stored_state(plugin, self.telemetry.as_ref());
        let stable_id = plugin.descriptor().stable_id.clone();
        Ok(self.presets.save_snapshot(name, stable_id, stored))
    }

    pub fn rename_snapshot(
        &mut self,
        id: &str,
        name: String,
    ) -> Result<SnapshotSummary, HostError> {
        self.presets.rename_snapshot(id, name)
    }

    pub fn delete_snapshot(&mut self, id: &str) -> Result<(), HostError> {
        self.presets.delete_snapshot(id)
    }

    pub fn recall_snapshot(
        &mut self,
        id: &str,
    ) -> Result<(SnapshotSummary, Vec<ParamSyncEvent>), HostError> {
        let (summary, stored) = self.presets.get_snapshot(id)?;
        let syncs = self.apply_stored_state(&stored, "snapshot")?;
        Ok((summary, syncs))
    }

    pub fn ab_status(&self) -> AbStatus {
        self.presets.ab_status()
    }

    pub fn ab_action(
        &mut self,
        action: AbAction,
    ) -> Result<(AbStatus, Vec<ParamSyncEvent>), HostError> {
        let backend = &self.backend;
        let telemetry = self.telemetry.as_ref();
        let to_restore = self.presets.apply_ab_action(action, || {
            let plugin = backend
                .control()
                .active_plugin()
                .ok_or_else(|| HostError::StateFailed("no active plug-in loaded".into()))?;
            Ok(capture_stored_state(plugin, telemetry))
        })?;
        let syncs = match to_restore {
            Some(stored) => self.apply_stored_state(&stored, "ab")?,
            None => Vec::new(),
        };
        Ok((self.presets.ab_status(), syncs))
    }

    /// Captures and encodes one compact binary WebSocket telemetry frame.
    pub fn capture_telemetry_bytes(&mut self) -> Vec<u8> {
        self.telemetry_scratch.seq = self.telemetry_scratch.seq.wrapping_add(1);
        let metrics = self.backend.control().metrics();
        let plugin_loaded = self.backend.control().active_plugin().is_some();
        let has_dev = self.telemetry.is_some();
        if let Some(reader) = &self.telemetry {
            reader.read_meters(&mut self.telemetry_scratch.meters);
            reader.read_displays(
                &mut self.telemetry_scratch.display_f64,
                &mut self.telemetry_scratch.display_f32,
            );
        } else {
            self.telemetry_scratch.meters.clear();
            self.telemetry_scratch.display_f32.clear();
        }
        self.backend
            .control()
            .output_scope(&mut self.telemetry_scratch.scope);
        let frame = TelemetryFrame::from_snapshot(
            self.telemetry_scratch.seq,
            metrics,
            has_dev,
            plugin_loaded,
            self.router.bypass,
            self.telemetry_scratch.meters.clone(),
            self.telemetry_scratch.display_f32.clone(),
        )
        .with_output_scope(self.telemetry_scratch.scope.clone());
        frame.encode_binary()
    }

    fn apply_stored_state(
        &mut self,
        stored: &StoredState,
        origin: &str,
    ) -> Result<Vec<ParamSyncEvent>, HostError> {
        let telemetry = self.telemetry.as_ref();
        let param_updates: Vec<(u32, f64)> = {
            let plugin = self
                .backend
                .control_mut()
                .active_plugin_mut()
                .ok_or_else(|| HostError::StateFailed("no active plug-in loaded".into()))?;
            let _ = restore_stored_state(plugin, telemetry, stored);
            plugin
                .parameters()
                .iter()
                .map(|p| (p.id, plugin.get_param(p.id).unwrap_or(p.default_value)))
                .collect()
        };
        for &(param_id, value) in &param_updates {
            let _ = self
                .backend
                .control_mut()
                .send_event(HostEvent::ParamValue {
                    param_id,
                    value,
                    sample_offset: 0,
                });
        }
        let Some(plugin) = self.backend.control().active_plugin() else {
            return Ok(Vec::new());
        };
        let syncs: Vec<ParamSyncEvent> = param_updates
            .into_iter()
            .filter_map(|(id, v)| self.build_param_sync(plugin, id, Some(v), None, origin))
            .collect();
        self.record_param_syncs(&syncs);
        Ok(syncs)
    }

    fn resolve_param<'a>(
        &self,
        plugin: &'a LoadedPlugin,
        param_id: Option<u32>,
        index: Option<usize>,
        slider: Option<u32>,
    ) -> Result<&'a ParamInfo, HostError> {
        if let Some(id) = param_id {
            return plugin
                .parameters()
                .iter()
                .find(|p| p.id == id)
                .ok_or_else(|| {
                    HostError::InvalidParameter(format!("parameter id {id} not found"))
                });
        }
        if let Some(idx) = index {
            return plugin.parameters().get(idx).ok_or_else(|| {
                HostError::InvalidParameter(format!("parameter index {idx} out of range"))
            });
        }
        if let Some(slider_num) = slider {
            if let Some(map) = self
                .telemetry
                .as_ref()
                .and_then(|t| t.slider_for_number(slider_num))
                && let Some(p) = plugin.parameters().get(map.index)
            {
                return Ok(p);
            }
            if slider_num >= 1
                && let Some(p) = plugin.parameters().get((slider_num - 1) as usize)
            {
                return Ok(p);
            }
            return Err(HostError::InvalidParameter(format!(
                "slider {slider_num} not found"
            )));
        }
        Err(HostError::InvalidParameter(
            "expected `param_id`, `index`, or `slider`".into(),
        ))
    }

    fn build_param_sync(
        &self,
        plugin: &LoadedPlugin,
        param_id: u32,
        explicit_value: Option<f64>,
        gesture: Option<ParamGestureKind>,
        origin: &str,
    ) -> Option<ParamSyncEvent> {
        let info = plugin.parameters().iter().find(|p| p.id == param_id)?;
        let value = explicit_value
            .or_else(|| plugin.get_param(param_id).ok())
            .unwrap_or(info.default_value);
        let text = plugin
            .value_to_text(param_id, value)
            .unwrap_or_else(|_| format!("{value:.3}"));
        let slider = self
            .telemetry
            .as_ref()
            .and_then(|t| t.slider_for_index(info.index))
            .map(|s| s.slider);
        let plain_value = self
            .telemetry
            .as_ref()
            .and_then(|t| t.normalized_to_plain(info.index, value));
        Some(ParamSyncEvent {
            param_id,
            index: info.index,
            slider,
            value,
            plain_value,
            text,
            gesture,
            origin: origin.to_string(),
        })
    }
}

fn param_base_address(p: &ParamInfo) -> String {
    if p.module.is_empty() {
        if p.name.is_empty() {
            format!("param_{}", p.id)
        } else {
            p.name.clone()
        }
    } else {
        format!("{}/{}", p.module, p.name)
    }
}

fn build_param_slot_descriptors(params: &[ParamInfo]) -> Vec<ParamSlotDescriptor> {
    let base_addrs: Vec<String> = params.iter().map(param_base_address).collect();
    let mut counts: HashMap<&str, usize> = HashMap::with_capacity(base_addrs.len());
    for addr in &base_addrs {
        *counts.entry(addr.as_str()).or_insert(0) += 1;
    }
    let mut used: HashMap<String, usize> = HashMap::with_capacity(base_addrs.len());
    params
        .iter()
        .zip(&base_addrs)
        .map(|(p, base)| {
            let candidate = if counts.get(base.as_str()).copied().unwrap_or(0) > 1 {
                format!("{base}#{}", p.id)
            } else {
                base.clone()
            };
            let seen = used.entry(candidate.clone()).or_insert(0);
            let address = if *seen == 0 {
                candidate
            } else {
                format!("{candidate}@{}", p.index)
            };
            *seen += 1;
            ParamSlotDescriptor::with_wire_id(
                address,
                p.id,
                p.min_value,
                p.max_value,
                p.default_value,
            )
        })
        .collect()
}

fn is_positional_slider_wire_id(wire_id: u32, param_count: usize) -> bool {
    let limit = param_count.max(64);
    (1..=limit).any(|n| hash_param_id(&format!("s{n}")) == wire_id)
}

fn capture_stored_state(
    plugin: &LoadedPlugin,
    telemetry: Option<&DevTelemetryReader>,
) -> StoredState {
    let state_bytes = plugin.save_state().unwrap_or_default();
    let descs = build_param_slot_descriptors(plugin.parameters());
    let params = plugin
        .parameters()
        .iter()
        .zip(&descs)
        .map(|(p, desc)| {
            let value = plugin.get_param(p.id).unwrap_or(p.default_value);
            let plain_value = telemetry.and_then(|t| t.normalized_to_plain(p.index, value));
            let plain_bounds = telemetry
                .and_then(|t| t.slider_for_index(p.index))
                .map(|s| (s.min, s.max));
            let value_text = plugin.value_to_text(p.id, value).ok();
            let bounds_text = plugin
                .value_to_text(p.id, p.min_value)
                .ok()
                .zip(plugin.value_to_text(p.id, p.max_value).ok());
            StoredParam {
                wire_id: p.id,
                address: desc.address.clone(),
                value,
                min_value: p.min_value,
                max_value: p.max_value,
                plain_value,
                plain_bounds,
                value_text,
                bounds_text,
            }
        })
        .collect();
    StoredState {
        format: plugin.descriptor().format,
        state_bytes,
        params,
    }
}

/// Computes strictly clamped restored wire values for `new_descs` from `stored_params` using
/// IFC-26 Algorithm 1 (`preserve_param_values`), prioritizing semantic address matches and
/// falling back to unclaimed non-positional wire IDs.
fn reconcile_wire_param_values(
    stored_params: &[StoredParam],
    new_descs: &[ParamSlotDescriptor],
) -> Vec<(u32, f64)> {
    let prev_by_addr: Vec<(&str, f64)> = stored_params
        .iter()
        .map(|sp| (sp.address.as_str(), sp.value))
        .collect();
    let preserved = preserve_param_values(&prev_by_addr, new_descs);
    let max_count = stored_params.len().max(new_descs.len());

    // Track old indices already claimed by an exact semantic address match so wire-ID fallback
    // cannot steal a surviving parameter's value after a positional shift or rename.
    let mut claimed_old: Vec<bool> = vec![false; stored_params.len()];
    let mut matched_by_addr: Vec<bool> = vec![false; new_descs.len()];
    for (new_idx, desc) in new_descs.iter().enumerate() {
        if let Some(old_idx) = stored_params
            .iter()
            .position(|sp| sp.address == desc.address)
        {
            claimed_old[old_idx] = true;
            matched_by_addr[new_idx] = true;
        }
    }

    let mut out = Vec::with_capacity(new_descs.len());
    for (new_idx, desc) in new_descs.iter().enumerate() {
        let mut target = preserved[new_idx];
        if !matched_by_addr[new_idx]
            && !is_positional_slider_wire_id(desc.wire_id, max_count)
            && let Some(old_idx) = stored_params.iter().enumerate().find_map(|(idx, sp)| {
                (!claimed_old[idx] && sp.wire_id == desc.wire_id).then_some(idx)
            })
        {
            claimed_old[old_idx] = true;
            target = desc.clamp_value(stored_params[old_idx].value);
        }
        out.push((desc.wire_id, target));
    }
    out
}

fn restore_stored_state(
    plugin: &mut LoadedPlugin,
    new_telemetry: Option<&DevTelemetryReader>,
    stored: &StoredState,
) -> Vec<(u32, f64)> {
    let new_descs = build_param_slot_descriptors(plugin.parameters());
    let new_bounds_texts: Vec<Option<(String, String)>> = plugin
        .parameters()
        .iter()
        .map(|p| {
            let lo = plugin.value_to_text(p.id, p.min_value).ok()?;
            let hi = plugin.value_to_text(p.id, p.max_value).ok()?;
            Some((lo, hi))
        })
        .collect();

    let schema_unchanged = stored.params.len() == new_descs.len()
        && stored
            .params
            .iter()
            .zip(
                plugin
                    .parameters()
                    .iter()
                    .zip(&new_descs)
                    .zip(&new_bounds_texts),
            )
            .all(|(old, ((new_p, new_d), new_bt))| {
                let wire_same = old.wire_id == new_p.id
                    && old.address == new_d.address
                    && old.min_value.to_bits() == new_p.min_value.to_bits()
                    && old.max_value.to_bits() == new_p.max_value.to_bits();
                let new_plain_bounds = new_telemetry
                    .and_then(|t| t.slider_for_index(new_p.index))
                    .map(|s| (s.min, s.max));
                let plain_same = match (old.plain_bounds, new_plain_bounds) {
                    (Some((omin, omax)), Some((nmin, nmax))) => {
                        omin.to_bits() == nmin.to_bits() && omax.to_bits() == nmax.to_bits()
                    }
                    (None, None) => true,
                    _ => false,
                };
                let text_bounds_same = match (&old.bounds_text, new_bt) {
                    (Some(obt), Some(nbt)) => obt == nbt,
                    _ => true,
                };
                wire_same && plain_same && text_bounds_same
            });

    // Only replay opaque plug-in state blobs across matching formats with an identical parameter
    // schema; CLAP and VST3 frame state bytes differently, and structurally edited plug-ins
    // (reordered, added/removed, renamed, or re-bounded parameters) must restore through IFC-26
    // Algorithm 1 with strict `[min_value, max_value]` clamping instead of replaying an
    // incompatible positional state blob.
    let same_format = stored.format == plugin.descriptor().format;
    let loaded = same_format
        && schema_unchanged
        && !stored.state_bytes.is_empty()
        && plugin.load_state(&stored.state_bytes).is_ok();

    if loaded {
        let mut clamped_outliers = Vec::new();
        for (p, desc) in plugin.parameters().iter().zip(&new_descs) {
            if let Ok(cur) = plugin.get_param(p.id) {
                let clamped = desc.clamp_value(cur);
                if !cur.is_finite() || (clamped - cur).abs() > 0.0 {
                    clamped_outliers.push((p.id, clamped));
                }
            }
        }
        for &(id, val) in &clamped_outliers {
            let _ = plugin.set_param(id, val);
        }
        return clamped_outliers;
    }

    let wire_targets = reconcile_wire_param_values(&stored.params, &new_descs);

    // When dev telemetry is present on both sides, preserve and clamp in plain-value space first
    // so tightened or widened physical parameter bounds clamp accurately rather than rescaling.
    let prev_plain: Vec<(&str, f64)> = stored
        .params
        .iter()
        .filter_map(|sp| sp.plain_value.map(|pv| (sp.address.as_str(), pv)))
        .collect();

    let params_meta: Vec<(u32, usize)> = plugin
        .parameters()
        .iter()
        .map(|p| (p.id, p.index))
        .collect();

    let mut applied = Vec::with_capacity(new_descs.len());
    for (idx, ((param_id, param_index), desc)) in
        params_meta.iter().zip(&new_descs).enumerate()
    {
        let mut target_wire = wire_targets[idx].1;
        let is_unit_normalized_wire = desc.min == 0.0 && desc.max == 1.0;

        if is_unit_normalized_wire
            && !prev_plain.is_empty()
            && let Some(tele) = new_telemetry
            && let Some(slider) = tele.slider_for_index(*param_index)
        {
            let plain_desc = ParamSlotDescriptor::with_wire_id(
                desc.address.clone(),
                desc.wire_id,
                slider.min,
                slider.max,
                slider.default,
            );
            let preserved_plain = preserve_param_values(&prev_plain, &[plain_desc])[0];
            if let Some(norm) = tele.plain_to_normalized(*param_index, preserved_plain) {
                target_wire = desc.clamp_value(norm);
            }
        } else if is_unit_normalized_wire
            && let Some(old) = stored.params.iter().find(|sp| sp.address == desc.address)
            && let (Some(old_bt), Some(new_bt), Some(old_text)) =
                (&old.bounds_text, &new_bounds_texts[idx], &old.value_text)
            && old_bt != new_bt
            && let Ok(remapped) = plugin.text_to_value(*param_id, old_text)
        {
            target_wire = desc.clamp_value(remapped);
        }

        let _ = plugin.set_param(*param_id, target_wire);
        applied.push((*param_id, target_wire));
    }
    applied
}

fn snapshot_summary(snap: &StateSnapshot) -> SnapshotSummary {
    SnapshotSummary {
        id: snap.id.clone(),
        name: snap.name.clone(),
        plugin_stable_id: snap.plugin_stable_id.clone(),
        created_at_ms: snap.created_at_ms,
        has_state: !snap.stored.state_bytes.is_empty(),
    }
}

fn should_sync_control_param(driver_mode: DriverMode, format: PluginFormat) -> bool {
    driver_mode == DriverMode::Dummy || format == PluginFormat::Vst3
}

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_millis() as u64)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn should_sync_control_param_policy_covers_driver_and_format_pairs() {
        assert!(should_sync_control_param(
            DriverMode::Dummy,
            PluginFormat::Clap
        ));
        assert!(should_sync_control_param(
            DriverMode::Dummy,
            PluginFormat::Vst3
        ));
        assert!(should_sync_control_param(
            DriverMode::Realtime,
            PluginFormat::Vst3
        ));
        assert!(!should_sync_control_param(
            DriverMode::Realtime,
            PluginFormat::Clap
        ));
    }

    #[test]
    fn reconcile_wire_param_values_clamps_reorders_and_resets_renames() {
        let s1 = hash_param_id("s1");
        let s2 = hash_param_id("s2");
        let semantic_id = hash_param_id("filter.cutoff");

        let stored = vec![
            StoredParam {
                wire_id: s1,
                address: "Gain".into(),
                value: 1.8,
                min_value: 0.0,
                max_value: 2.0,
                plain_value: None,
                plain_bounds: None,
                value_text: None,
                bounds_text: None,
            },
            StoredParam {
                wire_id: s2,
                address: "Pan".into(),
                value: -0.4,
                min_value: -1.0,
                max_value: 1.0,
                plain_value: None,
                plain_bounds: None,
                value_text: None,
                bounds_text: None,
            },
            StoredParam {
                wire_id: semantic_id,
                address: "Cutoff".into(),
                value: 18_000.0,
                min_value: 20.0,
                max_value: 20_000.0,
                plain_value: None,
                plain_bounds: None,
                value_text: None,
                bounds_text: None,
            },
            StoredParam {
                wire_id: 9999,
                address: "Bad".into(),
                value: f64::NAN,
                min_value: 0.0,
                max_value: 1.0,
                plain_value: None,
                plain_bounds: None,
                value_text: None,
                bounds_text: None,
            },
        ];

        // Reorder Gain/Pan (positional s1/s2 swapped!), tighten Gain max to 1.2,
        // rename Pan -> Balance (must reset to default, NOT steal s2),
        // keep non-positional semantic wire_id with updated label & tightened max = 10_000,
        // and sanitize NaN back to clamped default.
        let new_descs = vec![
            ParamSlotDescriptor::with_wire_id("Balance", s1, -1.0, 1.0, 0.0),
            ParamSlotDescriptor::with_wire_id("Gain", s2, 0.0, 1.2, 0.75),
            ParamSlotDescriptor::with_wire_id("Cutoff Hz", semantic_id, 20.0, 10_000.0, 1_000.0),
            ParamSlotDescriptor::with_wire_id("Bad", 9999, 0.0, 1.0, 0.3),
        ];

        let restored = reconcile_wire_param_values(&stored, &new_descs);
        assert_eq!(
            restored,
            vec![
                (s1, 0.0),           // Balance is new/renamed -> reset to default
                (s2, 1.2),           // Gain matched by address, clamped 1.8 -> 1.2
                (semantic_id, 10_000.0), // non-positional wire_id matched & clamped
                (9999, 0.3),         // NaN fell back to default 0.3
            ]
        );
    }

    #[test]
    fn build_param_slot_descriptors_formats_module_and_disambiguates_duplicates() {
        let make = |id, index, module: &str, name: &str| ParamInfo {
            id,
            index,
            name: name.into(),
            module: module.into(),
            unit: String::new(),
            min_value: 0.0,
            max_value: 1.0,
            default_value: 0.5,
            step_count: 0,
            is_automatable: true,
            is_stepped: false,
            is_enum: false,
            is_hidden: false,
            is_read_only: false,
            is_bypass: false,
        };
        let params = vec![
            make(10, 0, "filter", "Cutoff"),
            make(11, 1, "", "Gain"),
            make(12, 2, "", "Gain"),
            make(13, 3, "", ""),
        ];
        let descs = build_param_slot_descriptors(&params);
        assert_eq!(descs[0].address, "filter/Cutoff");
        assert_eq!(descs[1].address, "Gain#11");
        assert_eq!(descs[2].address, "Gain#12");
        assert_eq!(descs[3].address, "param_13");
    }
}
