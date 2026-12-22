//! Shared DSP execution trait and typed modular port metadata (`MIT OR Apache-2.0`).
//!
//! `CompiledDsp` matches the inherent API emitted on `pub struct Dsp` by `gedk-fx-compiler`,
//! allowing modular hosts to store compiled `.gedk` modules uniformly as `Box<dyn CompiledDsp>`
//! or wrap them in monomorphized polyphonic voice adapters.

use serde::{Deserialize, Serialize};

/// Semantic signal kind for a modular jack or audio bus channel.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PortKind {
    /// Audio-rate AC signal (Eurorack nominal ±5 V, DAW HostAudio ±10 V).
    #[default]
    Audio,
    /// Continuous control voltage (unipolar `0..+10 V` or bipolar `±5 V`).
    Cv,
    /// Gate signal (`0 V` low, `+10 V` high).
    Gate,
    /// Short trigger/clock pulse (`0 V` idle, `+10 V` pulse).
    Trigger,
    /// Pitch control voltage (`1 V/oct`, `0 V = C4 = 261.6256 Hz`).
    #[serde(rename = "1v_oct", alias = "v_oct", alias = "voct")]
    VOct,
}

impl PortKind {
    pub fn from_spec_str(s: &str) -> Option<Self> {
        match s.trim().to_ascii_lowercase().as_str() {
            "audio" => Some(Self::Audio),
            "cv" => Some(Self::Cv),
            "gate" => Some(Self::Gate),
            "trigger" | "trig" | "clock" => Some(Self::Trigger),
            "1v_oct" | "1v-oct" | "1v/oct" | "v_oct" | "voct" | "pitch" => Some(Self::VOct),
            _ => None,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Audio => "audio",
            Self::Cv => "cv",
            Self::Gate => "gate",
            Self::Trigger => "trigger",
            Self::VOct => "1v_oct",
        }
    }

    /// Default electrical polarity hint for this port kind.
    pub fn default_polarity(self) -> SignalPolarity {
        match self {
            Self::Audio | Self::VOct => SignalPolarity::Bipolar,
            Self::Cv | Self::Gate | Self::Trigger => SignalPolarity::Unipolar,
        }
    }

    /// Default nominal voltage bounds `(min, max)` for this port kind and polarity.
    pub fn default_voltage_range(self, polarity: SignalPolarity) -> (f64, f64) {
        match (self, polarity) {
            (Self::Audio, _) => (-5.0, 5.0),
            (Self::VOct, _) => (-5.0, 5.0),
            (Self::Gate | Self::Trigger, _) => (0.0, 10.0),
            (Self::Cv, SignalPolarity::Bipolar) => (-5.0, 5.0),
            (Self::Cv, SignalPolarity::Unipolar) => (0.0, 10.0),
        }
    }
}

/// Voltage polarity hint for a modular port or bus.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SignalPolarity {
    #[default]
    Bipolar,
    Unipolar,
}

impl SignalPolarity {
    pub fn from_spec_str(s: &str) -> Option<Self> {
        match s.trim().to_ascii_lowercase().as_str() {
            "bipolar" => Some(Self::Bipolar),
            "unipolar" => Some(Self::Unipolar),
            _ => None,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Bipolar => "bipolar",
            Self::Unipolar => "unipolar",
        }
    }
}

/// Typed metadata for one input or output port (jack/channel).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PortMeta {
    pub name: String,
    pub kind: PortKind,
    pub polarity: SignalPolarity,
    /// Voltage supplied when the port is disconnected (normalling default).
    pub normal_voltage: f64,
    pub min_voltage: f64,
    pub max_voltage: f64,
}

impl PortMeta {
    pub fn new(
        name: impl Into<String>,
        kind: PortKind,
        polarity: SignalPolarity,
        normal_voltage: f64,
    ) -> Self {
        let (min_voltage, max_voltage) = kind.default_voltage_range(polarity);
        Self {
            name: name.into(),
            kind,
            polarity,
            normal_voltage,
            min_voltage,
            max_voltage,
        }
    }

    pub fn audio(name: impl Into<String>) -> Self {
        Self::new(name, PortKind::Audio, SignalPolarity::Bipolar, 0.0)
    }

    pub fn cv_bipolar(name: impl Into<String>, normal_voltage: f64) -> Self {
        Self::new(name, PortKind::Cv, SignalPolarity::Bipolar, normal_voltage)
    }

    pub fn cv_unipolar(name: impl Into<String>, normal_voltage: f64) -> Self {
        Self::new(name, PortKind::Cv, SignalPolarity::Unipolar, normal_voltage)
    }

    pub fn gate(name: impl Into<String>) -> Self {
        Self::new(name, PortKind::Gate, SignalPolarity::Unipolar, 0.0)
    }

    pub fn trigger(name: impl Into<String>) -> Self {
        Self::new(name, PortKind::Trigger, SignalPolarity::Unipolar, 0.0)
    }

    pub fn voct(name: impl Into<String>) -> Self {
        Self::new(name, PortKind::VOct, SignalPolarity::Bipolar, 0.0)
    }
}

/// Uniform runtime contract implemented by every compiled `gedk` DSP struct and live IR evaluator.
pub trait CompiledDsp: Send {
    fn num_inputs(&self) -> usize;
    fn num_outputs(&self) -> usize;
    fn num_params(&self) -> usize;
    fn num_meters(&self) -> usize;
    fn num_display_buffers(&self) -> usize;

    fn init(&mut self, sample_rate: f64);
    fn reset(&mut self);
    fn set_voice_seed(&mut self, voice_index: u32);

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
    fn set_host_block_size(&mut self, host_frames: usize);

    fn begin_block(&mut self, samplesblock: usize);
    fn process_sample(&mut self, inputs: &[f64], outputs: &mut [f64]);
    fn process_block(&mut self, inputs: &[&[f64]], outputs: &mut [&mut [f64]], num_frames: usize);
    fn process_block_without_begin(
        &mut self,
        inputs: &[&[f64]],
        outputs: &mut [&mut [f64]],
        num_frames: usize,
    );

    fn push_midi_short(&mut self, offset: u32, status: u8, data1: u8, data2: u8);
    /// Advances the block MIDI timeline up to `sample_offset` without stepping audio,
    /// used when a polyphonic voice activates mid-block inside per-sample processing.
    fn advance_midi_to(&mut self, _sample_offset: usize) {}
    /// Applies queued block MIDI events to the MIDI state machine without running audio DSP,
    /// keeping inactive polyphonic voices synchronized across held-note/release changes.
    fn sync_midi_only(&mut self, _samplesblock: usize) {}

    fn read_meter(&self, index: usize) -> f64;
    fn display_buffer(&self, index: usize) -> &[f64];

    fn pdc_delay(&self) -> f64 {
        0.0
    }
    fn ext_tail_size(&self) -> f64 {
        0.0
    }
}
