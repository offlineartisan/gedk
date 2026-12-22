//! Static descriptors, [`NativeDsp`] trait, and [`EffectSpec`] contract for native gedk effects.
//!
//! All descriptor types in this module are plain Rust values with no dependency on
//! plug-in format crates such as `nih_plug`.

use std::sync::Arc;
use std::sync::atomic::AtomicU64;

use gedk_fx_spec::PanelSizes;

/// How a parameter is exposed to hosts.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ParamKind {
    Continuous,
    Toggle,
    Choice,
}

impl ParamKind {
    /// Returns the lowercase wire name (`"continuous"`, `"toggle"`, or `"choice"`).
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Continuous => "continuous",
            Self::Toggle => "toggle",
            Self::Choice => "choice",
        }
    }
}

/// Scaling curve for a continuous parameter.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub enum ParamScale {
    #[default]
    Linear,
    /// Logarithmic curve with optional center value.
    Log(Option<f64>),
    /// Power/square curve with optional exponent.
    Sqr(Option<f64>),
}

impl ParamScale {
    /// Returns the lowercase wire name (`"linear"`, `"log"`, or `"sqr"`).
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Linear => "linear",
            Self::Log(_) => "log",
            Self::Sqr(_) => "sqr",
        }
    }
}

/// One user parameter (a gedk slider).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ParamSpec {
    /// 1-based slider number.
    pub number: u32,
    pub name: &'static str,
    /// Optional explicit label; defaults to `name` when empty.
    pub label: &'static str,
    pub kind: ParamKind,
    pub default: f64,
    pub min: f64,
    pub max: f64,
    pub step: f64,
    pub choices: &'static [&'static str],
    pub scale: ParamScale,
    pub hidden: bool,
    /// Unit suffix shown after values, such as `"dB"` or `"Hz"`.
    pub unit: &'static str,
    /// Optional MIDI CC binding (`0..=127`).
    pub midi_cc: Option<u8>,
    /// Optional smoothing time in milliseconds (`0.0` disables engine-side smoothing).
    pub smooth_ms: f64,
}

impl ParamSpec {
    /// Returns `true` when this parameter uses a logarithmic curve.
    pub const fn is_log(&self) -> bool {
        matches!(self.scale, ParamScale::Log(_))
    }

    /// Returns the display label, falling back to [`Self::name`] when `label` is empty.
    pub const fn display_label(&self) -> &'static str {
        if self.label.is_empty() {
            self.name
        } else {
            self.label
        }
    }

    /// Formats `value` for host display using this parameter's kind, step, choices, and unit.
    pub fn format_value(&self, value: f64) -> String {
        format_param_value(
            self.kind,
            self.min,
            self.step,
            self.unit,
            self.choices,
            value,
        )
    }
}

pub(crate) fn decimals_for_step(step: f64) -> usize {
    if step <= 0.0 || !step.is_finite() {
        return 2;
    }
    let mut decimals = 0;
    let mut s = step;
    while decimals < 6 && (s - s.round()).abs() > 1e-9 {
        s *= 10.0;
        decimals += 1;
    }
    decimals
}

fn format_param_value<S: AsRef<str>>(
    kind: ParamKind,
    min: f64,
    step: f64,
    unit: &str,
    choices: &[S],
    value: f64,
) -> String {
    match kind {
        ParamKind::Toggle => {
            if value >= 0.5 {
                "On".to_string()
            } else {
                "Off".to_string()
            }
        }
        ParamKind::Choice => {
            let rounded = value.round() as i32;
            let offset = rounded - min.round() as i32;
            if offset >= 0
                && let Some(choice) = choices.get(offset as usize)
            {
                return choice.as_ref().to_string();
            }
            rounded.to_string()
        }
        ParamKind::Continuous => {
            let decimals = decimals_for_step(step);
            let scale = 10_f64.powi(decimals as i32);
            let mut normalized = (value * scale).round() / scale;
            if normalized == 0.0 {
                normalized = 0.0;
            }
            let text = format!("{normalized:.decimals$}");
            let unit = unit.trim();
            if unit.is_empty() {
                text
            } else {
                format!("{text} {unit}")
            }
        }
    }
}

/// One audio bus (main or auxiliary/sidechain).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AudioBusSpec {
    pub name: &'static str,
    pub channels: u32,
    pub is_main: bool,
    pub optional: bool,
}

/// One supported bus layout for an effect.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BusLayoutSpec {
    pub main_input_channels: u32,
    pub main_output_channels: u32,
    pub aux_inputs: &'static [AudioBusSpec],
    pub aux_outputs: &'static [AudioBusSpec],
}

impl BusLayoutSpec {
    /// Standard mono in, mono out layout.
    pub const fn mono() -> Self {
        Self {
            main_input_channels: 1,
            main_output_channels: 1,
            aux_inputs: &[],
            aux_outputs: &[],
        }
    }

    /// Standard stereo in, stereo out layout.
    pub const fn stereo() -> Self {
        Self {
            main_input_channels: 2,
            main_output_channels: 2,
            aux_inputs: &[],
            aux_outputs: &[],
        }
    }

    /// Standard stereo instrument (0 inputs, 2 outputs) layout.
    pub const fn synth_stereo() -> Self {
        Self {
            main_input_channels: 0,
            main_output_channels: 2,
            aux_inputs: &[],
            aux_outputs: &[],
        }
    }

    /// Total flattened input channel count across main and auxiliary input buses.
    pub const fn total_input_channels(&self) -> usize {
        let mut total = self.main_input_channels as usize;
        let mut i = 0;
        while i < self.aux_inputs.len() {
            total += self.aux_inputs[i].channels as usize;
            i += 1;
        }
        total
    }

    /// Total flattened output channel count across main and auxiliary output buses.
    pub const fn total_output_channels(&self) -> usize {
        let mut total = self.main_output_channels as usize;
        let mut i = 0;
        while i < self.aux_outputs.len() {
            total += self.aux_outputs[i].channels as usize;
            i += 1;
        }
        total
    }
}

/// MIDI input/output capability of an effect.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum MidiIoConfig {
    #[default]
    None,
    /// Notes, pressure, and expression.
    Basic,
    /// Full MIDI including CCs, pitch bend, aftertouch, and SysEx.
    Full,
}

impl MidiIoConfig {
    /// Returns `true` when MIDI is enabled at any level.
    pub const fn is_enabled(self) -> bool {
        !matches!(self, Self::None)
    }
}

/// Format-agnostic plug-in classification tags translated by optional format wrappers.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PluginFeature {
    Instrument,
    AudioEffect,
    NoteEffect,
    Analyzer,
    Synthesizer,
    Sampler,
    Drum,
    DrumMachine,
    Filter,
    Phaser,
    Equalizer,
    Deesser,
    PhaseVocoder,
    Granular,
    FrequencyShifter,
    PitchShifter,
    Distortion,
    TransientShaper,
    Compressor,
    Expander,
    Gate,
    Limiter,
    Flanger,
    Chorus,
    Delay,
    Reverb,
    Tremolo,
    Glitch,
    Utility,
    PitchCorrection,
    Restoration,
    MultiEffects,
    Mixing,
    Mastering,
    Mono,
    Stereo,
    Surround,
    Ambisonic,
    Custom(&'static str),
}

/// One display buffer the panel reads.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DisplaySpec {
    pub name: &'static str,
    pub len: usize,
}

/// Decoded interleaved floating-point audio resource.
#[derive(Debug, Clone, PartialEq)]
pub struct AudioResourceData {
    pub channels: usize,
    pub sample_rate: f64,
    pub interleaved: Vec<f64>,
}

/// Host-supplied loader for `defineResource(...)` binary and audio assets.
pub trait ResourceProvider: Send {
    /// Loads raw bytes for a named or handle-indexed resource.
    fn load_bytes(&mut self, name: &str) -> Option<Vec<u8>>;

    /// Loads decoded audio samples for an audio resource, if supported.
    fn load_audio(&mut self, _name: &str) -> Option<AudioResourceData> {
        None
    }
}

/// Pure-Rust native DSP struct emitted by `gedk-fx-compiler`, seen through a trait.
///
/// [`impl_native_dsp!`](crate::impl_native_dsp) implements this trait by delegating
/// 1-to-1 to the inherent methods emitted by `gedk_fx_compiler::native_dsp`.
pub trait NativeDsp: Send + 'static {
    const NUM_INPUTS: usize;
    const NUM_OUTPUTS: usize;
    const NUM_PARAMS: usize;
    const NUM_METERS: usize;
    const NUM_DISPLAY_BUFFERS: usize;
    const IS_INSTRUMENT: bool;

    fn new() -> Self;
    fn set_voice_seed(&mut self, voice_index: u32);
    fn init(&mut self, sample_rate: f64);
    fn reset(&mut self);
    fn set_param(&mut self, index: usize, value: f64);
    fn get_param(&self, index: usize) -> f64;
    fn apply_sliders(&mut self);
    fn set_transport(
        &mut self,
        tempo: f64,
        play_state: i32,
        play_position: f64,
        beat_position: f64,
        ts_num: i32,
        ts_denom: i32,
    );
    fn push_midi_short(&mut self, offset: u32, status: u8, data1: u8, data2: u8);
    fn push_midi_sysex(&mut self, offset: u32, bytes: &[u8]);
    fn drain_midi_out(&mut self, f: &mut dyn FnMut(u32, &[u8]));
    /// Returns the count of the MIDI messages that this DSP dropped since the last call,
    /// and sets the count to zero. A DSP drops a message that finds no room in one of its
    /// lists, and it never makes a list larger on the audio thread.
    fn take_midi_dropped(&mut self) -> u32 {
        0
    }
    fn load_resource_bytes(&mut self, handle_or_name: &str, data: &[u8]);
    fn load_audio_resource(
        &mut self,
        handle_or_name: &str,
        channels: usize,
        sample_rate: f64,
        interleaved: &[f64],
    );
    fn set_gmem(&mut self, gmem: Option<Arc<Vec<AtomicU64>>>);
    fn begin_block(&mut self, samplesblock: usize);
    fn process_sample(&mut self, inputs: &[f64], outputs: &mut [f64]);
    fn process_block(&mut self, inputs: &[&[f64]], outputs: &mut [&mut [f64]], num_frames: usize);
    fn read_meter(&self, index: usize) -> f64;
    fn write_meter(&mut self, index: usize, value: f64);
    fn display_buffer(&self, index: usize) -> &[f64];
    fn pdc_delay(&self) -> f64;
    fn ext_tail_size(&self) -> f64;
    fn serialize_save(&mut self) -> Vec<f64>;
    fn serialize_load(&mut self, state: &[f64]);
}

/// Implements [`NativeDsp`] for a generated `gedk-fx-compiler` `Dsp` struct.
#[macro_export]
macro_rules! impl_native_dsp {
    ($dsp:ty) => {
        impl $crate::NativeDsp for $dsp {
            const NUM_INPUTS: usize = <$dsp>::NUM_INPUTS;
            const NUM_OUTPUTS: usize = <$dsp>::NUM_OUTPUTS;
            const NUM_PARAMS: usize = <$dsp>::NUM_PARAMS;
            const NUM_METERS: usize = <$dsp>::NUM_METERS;
            const NUM_DISPLAY_BUFFERS: usize = <$dsp>::NUM_DISPLAY_BUFFERS;
            const IS_INSTRUMENT: bool = <$dsp>::IS_INSTRUMENT;

            fn new() -> Self {
                <$dsp>::new()
            }

            fn set_voice_seed(&mut self, voice_index: u32) {
                <$dsp>::set_voice_seed(self, voice_index);
            }

            fn init(&mut self, sample_rate: f64) {
                <$dsp>::init(self, sample_rate);
            }

            fn reset(&mut self) {
                <$dsp>::reset(self);
            }

            fn set_param(&mut self, index: usize, value: f64) {
                <$dsp>::set_param(self, index, value);
            }

            fn get_param(&self, index: usize) -> f64 {
                <$dsp>::get_param(self, index)
            }

            fn apply_sliders(&mut self) {
                <$dsp>::apply_sliders(self);
            }

            fn set_transport(
                &mut self,
                tempo: f64,
                play_state: i32,
                play_position: f64,
                beat_position: f64,
                ts_num: i32,
                ts_denom: i32,
            ) {
                <$dsp>::set_transport(
                    self,
                    tempo,
                    play_state,
                    play_position,
                    beat_position,
                    ts_num,
                    ts_denom,
                );
            }

            fn push_midi_short(&mut self, offset: u32, status: u8, data1: u8, data2: u8) {
                <$dsp>::push_midi_short(self, offset, status, data1, data2);
            }

            fn push_midi_sysex(&mut self, offset: u32, bytes: &[u8]) {
                <$dsp>::push_midi_sysex(self, offset, bytes);
            }

            fn drain_midi_out(&mut self, f: &mut dyn FnMut(u32, &[u8])) {
                <$dsp>::drain_midi_out(self, |offset, bytes| f(offset, bytes));
            }

            fn take_midi_dropped(&mut self) -> u32 {
                <$dsp>::take_midi_dropped(self)
            }

            fn load_resource_bytes(&mut self, handle_or_name: &str, data: &[u8]) {
                <$dsp>::load_resource_bytes(self, handle_or_name, data);
            }

            fn load_audio_resource(
                &mut self,
                handle_or_name: &str,
                channels: usize,
                sample_rate: f64,
                interleaved: &[f64],
            ) {
                <$dsp>::load_audio_resource(
                    self,
                    handle_or_name,
                    channels,
                    sample_rate,
                    interleaved,
                );
            }

            fn set_gmem(
                &mut self,
                gmem: Option<::std::sync::Arc<Vec<::std::sync::atomic::AtomicU64>>>,
            ) {
                <$dsp>::set_gmem(self, gmem);
            }

            fn begin_block(&mut self, samplesblock: usize) {
                <$dsp>::begin_block(self, samplesblock);
            }

            fn process_sample(&mut self, inputs: &[f64], outputs: &mut [f64]) {
                <$dsp>::process_sample(self, inputs, outputs);
            }

            fn process_block(
                &mut self,
                inputs: &[&[f64]],
                outputs: &mut [&mut [f64]],
                num_frames: usize,
            ) {
                <$dsp>::process_block(self, inputs, outputs, num_frames);
            }

            fn read_meter(&self, index: usize) -> f64 {
                <$dsp>::read_meter(self, index)
            }

            fn write_meter(&mut self, index: usize, value: f64) {
                <$dsp>::write_meter(self, index, value);
            }

            fn display_buffer(&self, index: usize) -> &[f64] {
                <$dsp>::display_buffer(self, index)
            }

            fn pdc_delay(&self) -> f64 {
                <$dsp>::pdc_delay(self)
            }

            fn ext_tail_size(&self) -> f64 {
                <$dsp>::ext_tail_size(self)
            }

            fn serialize_save(&mut self) -> Vec<f64> {
                <$dsp>::serialize_save(self)
            }

            fn serialize_load(&mut self, state: &[f64]) {
                <$dsp>::serialize_load(self, state);
            }
        }
    };
}

/// Static contract describing one generated native effect.
pub trait EffectSpec: 'static + Send + Sync {
    type Dsp: NativeDsp;

    const NAME: &'static str;
    const VENDOR: &'static str;
    const URL: &'static str = "";
    const EMAIL: &'static str = "";
    const VERSION: &'static str;
    const DESCRIPTION: &'static str;
    const CLAP_ID: &'static str;
    const LV2_URI: &'static str;
    const VST3_CLASS_ID: [u8; 16];
    const FEATURES: &'static [PluginFeature] = &[PluginFeature::AudioEffect];
    const BUS_LAYOUTS: &'static [BusLayoutSpec];

    const PARAMS: &'static [ParamSpec];
    /// Meter probe names in link order (matches DSP meter index `0..METERS.len()`).
    const METERS: &'static [&'static str] = &[];
    /// Optional source variable names for meters in link order.
    const METER_NAMES: &'static [&'static str] = &[];
    /// Display buffers in link order (matches DSP display index `0..DISPLAYS.len()`).
    const DISPLAYS: &'static [DisplaySpec] = &[];
    /// Declared resource names/paths for `defineResource(...)`.
    const RESOURCES: &'static [&'static str] = &[];
    /// Optional shared `gmem` namespace name.
    const GMEM_NAME: Option<&'static str> = None;

    /// Fallback latency in samples when the DSP does not report a dynamic `pdc_delay`.
    const LATENCY: u32 = 0;
    /// Fallback tail in samples (`u32::MAX` = infinite) when the DSP does not report `ext_tail_size`.
    const TAIL: u32 = 0;
    const MIDI_INPUT: MidiIoConfig = MidiIoConfig::None;
    const MIDI_OUTPUT: MidiIoConfig = MidiIoConfig::None;
    /// Default polyphony; `None` runs one voice with clean mono retrigger handling.
    const NVOICES: Option<u32> = None;
    const HAS_SERIALIZE: bool = false;
    const RETINA: bool = false;
    /// Logical panel size when the effect has a Rust `gedk` panel (`<entry>.panel.rs`).
    /// A plug-in window opens at this size. For a panel with `UI_SIZES` it is the md box.
    const UI_SIZE: Option<(u32, u32)> = None;
    /// The sizes of a resizable panel: the box of sm, and the boxes that md and lg open at.
    /// `None` for a panel with the one size `UI_SIZE`.
    const UI_SIZES: Option<PanelSizes> = None;

    /// The effect's Rust `gedk` panel (`<entry>.panel.rs`), when it has one.
    #[cfg(feature = "gedk")]
    const GEDK_PANEL: Option<gedk_fx_ui::PanelSpec> = None;
}

/// Owned runtime copy of [`AudioBusSpec`] for type-erased hosts and dynamic ABI loading.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OwnedAudioBusSpec {
    pub name: String,
    pub channels: u32,
    pub is_main: bool,
    pub optional: bool,
}

impl From<&AudioBusSpec> for OwnedAudioBusSpec {
    fn from(spec: &AudioBusSpec) -> Self {
        Self {
            name: spec.name.to_string(),
            channels: spec.channels,
            is_main: spec.is_main,
            optional: spec.optional,
        }
    }
}

/// Owned runtime copy of [`BusLayoutSpec`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OwnedBusLayoutSpec {
    pub main_input_channels: u32,
    pub main_output_channels: u32,
    pub aux_inputs: Vec<OwnedAudioBusSpec>,
    pub aux_outputs: Vec<OwnedAudioBusSpec>,
}

impl From<&BusLayoutSpec> for OwnedBusLayoutSpec {
    fn from(spec: &BusLayoutSpec) -> Self {
        Self {
            main_input_channels: spec.main_input_channels,
            main_output_channels: spec.main_output_channels,
            aux_inputs: spec.aux_inputs.iter().map(Into::into).collect(),
            aux_outputs: spec.aux_outputs.iter().map(Into::into).collect(),
        }
    }
}

/// Owned runtime copy of [`ParamSpec`].
#[derive(Debug, Clone, PartialEq)]
pub struct OwnedParamSpec {
    pub number: u32,
    pub name: String,
    pub label: String,
    pub kind: ParamKind,
    pub default: f64,
    pub min: f64,
    pub max: f64,
    pub step: f64,
    pub choices: Vec<String>,
    pub scale: ParamScale,
    pub hidden: bool,
    pub unit: String,
    pub midi_cc: Option<u8>,
    pub smooth_ms: f64,
}

impl OwnedParamSpec {
    /// Formats `value` for host display using this parameter's kind, step, choices, and unit.
    pub fn format_value(&self, value: f64) -> String {
        format_param_value(
            self.kind,
            self.min,
            self.step,
            &self.unit,
            &self.choices,
            value,
        )
    }
}

impl From<&ParamSpec> for OwnedParamSpec {
    fn from(p: &ParamSpec) -> Self {
        Self {
            number: p.number,
            name: p.name.to_string(),
            label: p.display_label().to_string(),
            kind: p.kind,
            default: p.default,
            min: p.min,
            max: p.max,
            step: p.step,
            choices: p.choices.iter().map(|c| (*c).to_string()).collect(),
            scale: p.scale,
            hidden: p.hidden,
            unit: p.unit.to_string(),
            midi_cc: p.midi_cc,
            smooth_ms: p.smooth_ms,
        }
    }
}

/// Owned runtime copy of [`DisplaySpec`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OwnedDisplaySpec {
    pub name: String,
    pub len: usize,
}

impl From<&DisplaySpec> for OwnedDisplaySpec {
    fn from(d: &DisplaySpec) -> Self {
        Self {
            name: d.name.to_string(),
            len: d.len,
        }
    }
}

/// Runtime-owned metadata descriptor returned by [`crate::device::Device::spec`].
#[derive(Debug, Clone, PartialEq)]
pub struct EffectDescriptor {
    pub name: String,
    pub vendor: String,
    pub url: String,
    pub email: String,
    pub version: String,
    pub description: String,
    pub clap_id: String,
    pub lv2_uri: String,
    pub vst3_class_id: [u8; 16],
    pub bus_layouts: Vec<OwnedBusLayoutSpec>,
    pub params: Vec<OwnedParamSpec>,
    pub meters: Vec<String>,
    pub displays: Vec<OwnedDisplaySpec>,
    pub resources: Vec<String>,
    pub num_inputs: usize,
    pub num_outputs: usize,
    pub midi_input: MidiIoConfig,
    pub midi_output: MidiIoConfig,
    pub default_voices: Option<u32>,
    pub has_serialize: bool,
    pub retina: bool,
    pub ui_size: Option<(u32, u32)>,
    /// The sizes of a panel that picks its layout from its box. See [`EffectSpec::UI_SIZES`].
    pub ui_sizes: Option<PanelSizes>,
    pub is_instrument: bool,
}

impl EffectDescriptor {
    /// Builds an owned descriptor from a static [`EffectSpec`].
    pub fn from_spec<S: EffectSpec>() -> Self {
        Self {
            name: S::NAME.to_string(),
            vendor: S::VENDOR.to_string(),
            url: S::URL.to_string(),
            email: S::EMAIL.to_string(),
            version: S::VERSION.to_string(),
            description: S::DESCRIPTION.to_string(),
            clap_id: S::CLAP_ID.to_string(),
            lv2_uri: S::LV2_URI.to_string(),
            vst3_class_id: S::VST3_CLASS_ID,
            bus_layouts: S::BUS_LAYOUTS.iter().map(Into::into).collect(),
            params: S::PARAMS.iter().map(Into::into).collect(),
            meters: S::METERS.iter().map(|m| (*m).to_string()).collect(),
            displays: S::DISPLAYS.iter().map(Into::into).collect(),
            resources: S::RESOURCES.iter().map(|r| (*r).to_string()).collect(),
            num_inputs: S::Dsp::NUM_INPUTS,
            num_outputs: S::Dsp::NUM_OUTPUTS,
            midi_input: S::MIDI_INPUT,
            midi_output: S::MIDI_OUTPUT,
            default_voices: S::NVOICES,
            has_serialize: S::HAS_SERIALIZE,
            retina: S::RETINA,
            ui_size: S::UI_SIZE,
            ui_sizes: S::UI_SIZES,
            is_instrument: S::Dsp::IS_INSTRUMENT,
        }
    }
}

/// Minimum logical editor size `(width, height)` in pixels for a resizable `PluginGrid` panel.
/// Keeps every plug-in editor window above the `sm` strip threshold (`height <= 168`).
pub const MIN_EDITOR_SIZE: (u32, u32) = (480, 320);

/// Clamps `(width, height)` to at least `min_size`, with each axis at least `1`.
pub(crate) const fn clamp_logical_size(
    width: u32,
    height: u32,
    min_size: (u32, u32),
) -> (u32, u32) {
    let min_w = if min_size.0 < 1 { 1 } else { min_size.0 };
    let min_h = if min_size.1 < 1 { 1 } else { min_size.1 };
    let w = if width < min_w { min_w } else { width };
    let h = if height < min_h { min_h } else { height };
    (w, h)
}

/// Clamps logical `(width, height)` to the valid editor bounds of `S`.
///
/// Resizable panels (`UI_SIZES.is_some()`) clamp each axis to at least [`MIN_EDITOR_SIZE`].
/// Fixed-size panels (`UI_SIZES.is_none()`) ignore the input and return `UI_SIZE` (or `(1, 1)`).
pub const fn clamp_editor_size<S: EffectSpec>(width: u32, height: u32) -> (u32, u32) {
    if S::UI_SIZES.is_some() {
        clamp_logical_size(width, height, MIN_EDITOR_SIZE)
    } else {
        match S::UI_SIZE {
            Some(size) => size,
            None => (1, 1),
        }
    }
}

/// Default opening logical `(width, height)` for `S`'s editor when no saved size exists.
///
/// Resizable `PluginGrid` panels open at `UI_SIZE` (or `UI_SIZES.md`), clamped to at least
/// [`MIN_EDITOR_SIZE`]. Fixed-size panels open at `UI_SIZE`.
pub const fn default_editor_size<S: EffectSpec>() -> (u32, u32) {
    match (S::UI_SIZE, S::UI_SIZES) {
        (Some((w, h)), Some(_)) => clamp_logical_size(w, h, MIN_EDITOR_SIZE),
        (None, Some(sizes)) => clamp_logical_size(sizes.md.0, sizes.md.1, MIN_EDITOR_SIZE),
        (Some(size), None) => size,
        (None, None) => (1, 1),
    }
}

/// Packs a logical `(width, height)` pair into one `u64` for lock-free atomic storage.
#[cfg(any(feature = "nih-plug", feature = "lv2"))]
pub(crate) const fn pack_editor_size(width: u32, height: u32) -> u64 {
    ((width as u64) << 32) | (height as u64)
}

/// Unpacks a logical `(width, height)` pair packed by [`pack_editor_size`].
#[cfg(any(feature = "nih-plug", feature = "lv2"))]
pub(crate) const fn unpack_editor_size(packed: u64) -> (u32, u32) {
    ((packed >> 32) as u32, packed as u32)
}

/// Parses `"<width>x<height>"` text for persisted editor dimensions.
#[cfg(feature = "nih-plug")]
pub(crate) fn parse_editor_size(raw: &str) -> Option<(u32, u32)> {
    let (w, h) = raw.trim().split_once('x')?;
    let w: u32 = w.trim().parse().ok()?;
    let h: u32 = h.trim().parse().ok()?;
    if w == 0 || h == 0 {
        return None;
    }
    Some((w, h))
}

/// Maps 1-based slider `number` to its 0-based parameter index.
pub fn param_index_for_number(params: &[ParamSpec], number: u32) -> Option<usize> {
    params.iter().position(|p| p.number == number)
}

/// Maps 1-based slider `number` to its 0-based parameter index in owned descriptors.
pub fn owned_param_index_for_number(params: &[OwnedParamSpec], number: u32) -> Option<usize> {
    params.iter().position(|p| p.number == number)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn continuous(step: f64, unit: &'static str) -> ParamSpec {
        ParamSpec {
            number: 1,
            name: "Gain",
            label: "Gain",
            kind: ParamKind::Continuous,
            default: 0.0,
            min: -35.0,
            max: 35.0,
            step,
            choices: &[],
            scale: ParamScale::Linear,
            hidden: false,
            unit,
            midi_cc: None,
            smooth_ms: 0.0,
        }
    }

    #[test]
    fn param_spec_formats_toggle_choice_and_continuous_values() {
        let toggle = ParamSpec {
            kind: ParamKind::Toggle,
            min: 0.0,
            max: 1.0,
            step: 1.0,
            unit: "",
            ..continuous(1.0, "")
        };
        assert_eq!(toggle.format_value(0.0), "Off");
        assert_eq!(toggle.format_value(1.0), "On");

        let choice = ParamSpec {
            kind: ParamKind::Choice,
            min: 0.0,
            max: 2.0,
            step: 1.0,
            choices: &["Left", "Stereo", "Right"],
            unit: "",
            ..continuous(1.0, "")
        };
        assert_eq!(choice.format_value(0.0), "Left");
        assert_eq!(choice.format_value(1.0), "Stereo");
        assert_eq!(choice.format_value(9.0), "9");

        assert_eq!(continuous(1.0, " Hz").format_value(120.0), "120 Hz");
        assert_eq!(continuous(0.1, " dB").format_value(-6.5), "-6.5 dB");
        assert_eq!(continuous(0.01, " dB").format_value(-0.001), "0.00 dB");
        assert_eq!(continuous(0.0, "").format_value(3.25), "3.25");
        assert_eq!(continuous(1.0, "%").format_value(50.0), "50 %");

        let owned = OwnedParamSpec::from(&continuous(0.01, " dB"));
        assert_eq!(owned.format_value(-6.25), "-6.25 dB");
    }
}
