use std::fmt::Write as _;
use std::path::PathBuf;

use serde::{Deserialize, Serialize};

/// Supported native plug-in formats.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum PluginFormat {
    Clap,
    Vst3,
}

/// Stable format-specific plug-in identifier (ADR 0004).
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(tag = "format", content = "value", rename_all = "lowercase")]
pub enum PluginId {
    /// Reverse-DNS CLAP identifier, such as `com.gedk.stereo-lowpass`.
    Clap(String),
    /// 16-byte VST3 class FUID in canonical platform-independent order.
    Vst3([u8; 16]),
}

impl PluginId {
    /// Returns the canonical string identifier (CLAP ID or 32-char uppercase VST3 FUID hex).
    pub fn as_stable_id(&self) -> String {
        match self {
            PluginId::Clap(id) => id.clone(),
            PluginId::Vst3(fuid) => format_fuid_hex(fuid),
        }
    }
}

/// Formats a 16-byte VST3 FUID as 32 uppercase hexadecimal characters.
pub fn format_fuid_hex(fuid: &[u8; 16]) -> String {
    let mut out = String::with_capacity(32);
    for b in fuid {
        let _ = write!(out, "{b:02X}");
    }
    out
}

/// Metadata describing a loaded CLAP or VST3 plug-in.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PluginDescriptor {
    pub format: PluginFormat,
    pub id: PluginId,
    pub stable_id: String,
    pub name: String,
    pub vendor: String,
    pub version: String,
    pub description: String,
    pub url: String,
    pub features: Vec<String>,
    pub bundle_path: PathBuf,
    pub binary_path: PathBuf,
}

/// Description of an input or output audio bus or port.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AudioPortInfo {
    pub index: u32,
    pub name: String,
    pub channel_count: u32,
    pub is_main: bool,
}

/// Description of an input or output note or MIDI port.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NotePortInfo {
    pub index: u32,
    pub name: String,
    pub supports_midi: bool,
}

/// Description of a single host-exposed plug-in parameter.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ParamInfo {
    pub id: u32,
    pub index: usize,
    pub name: String,
    pub module: String,
    pub unit: String,
    pub min_value: f64,
    pub max_value: f64,
    pub default_value: f64,
    pub step_count: i32,
    pub is_automatable: bool,
    pub is_stepped: bool,
    pub is_enum: bool,
    pub is_hidden: bool,
    pub is_read_only: bool,
    pub is_bypass: bool,
}

/// Kind of parameter automation gesture sent to or received from a plug-in.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ParamGestureKind {
    Begin,
    Change,
    End,
}

/// Input event delivered to a plug-in during an audio block.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub enum HostEvent {
    ParamGesture {
        kind: ParamGestureKind,
        param_id: u32,
        value: f64,
        sample_offset: u32,
    },
    ParamValue {
        param_id: u32,
        value: f64,
        sample_offset: u32,
    },
    NoteOn {
        channel: u8,
        key: u8,
        velocity: f32,
        sample_offset: u32,
    },
    NoteOff {
        channel: u8,
        key: u8,
        velocity: f32,
        sample_offset: u32,
    },
    MidiCc {
        channel: u8,
        cc: u8,
        value: f32,
        sample_offset: u32,
    },
    MidiRaw {
        data: [u8; 3],
        sample_offset: u32,
    },
}

impl HostEvent {
    pub fn sample_offset(&self) -> u32 {
        match *self {
            HostEvent::ParamGesture { sample_offset, .. }
            | HostEvent::ParamValue { sample_offset, .. }
            | HostEvent::NoteOn { sample_offset, .. }
            | HostEvent::NoteOff { sample_offset, .. }
            | HostEvent::MidiCc { sample_offset, .. }
            | HostEvent::MidiRaw { sample_offset, .. } => sample_offset,
        }
    }
}

/// Parameter gesture or automation update emitted by a plug-in to the host.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub enum PluginOutEvent {
    GestureBegin(u32),
    ParamValue { param_id: u32, value: f64 },
    GestureEnd(u32),
}

impl Default for PluginOutEvent {
    fn default() -> Self {
        Self::GestureBegin(0)
    }
}

impl gedk_fx_audio::FromRawMidi for HostEvent {
    fn from_raw_midi(data: [u8; 3], sample_offset: u32) -> Self {
        Self::MidiRaw {
            data,
            sample_offset,
        }
    }
}

pub use gedk_fx_audio::IoMetrics;

/// Per-block host transport state delivered to hosted CLAP and VST3 plug-ins.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct TransportInfo {
    pub tempo: f64,
    pub playing: bool,
    pub recording: bool,
    pub looping: bool,
    pub position_samples: i64,
    pub position_seconds: f64,
    pub beat_position: f64,
    pub bar_start_beat: f64,
    pub time_sig_num: u16,
    pub time_sig_denom: u16,
    pub loop_start_beats: f64,
    pub loop_end_beats: f64,
}

impl Default for TransportInfo {
    fn default() -> Self {
        Self {
            tempo: 120.0,
            playing: false,
            recording: false,
            looping: false,
            position_samples: 0,
            position_seconds: 0.0,
            beat_position: 0.0,
            bar_start_beat: 0.0,
            time_sig_num: 4,
            time_sig_denom: 4,
            loop_start_beats: 0.0,
            loop_end_beats: 0.0,
        }
    }
}

impl TransportInfo {
    /// Advances sample, second, beat, and bar-start positions by `frames` when playing.
    pub fn advance(&mut self, frames: usize, sample_rate: f64) {
        if !self.playing || frames == 0 || sample_rate <= 0.0 {
            return;
        }
        let dt = frames as f64 / sample_rate;
        self.position_samples = self.position_samples.saturating_add(frames as i64);
        self.position_seconds += dt;
        let tempo = self.tempo.max(1.0);
        let d_beats = dt * (tempo / 60.0);
        self.beat_position += d_beats;
        if self.looping && self.loop_end_beats > self.loop_start_beats {
            let span = self.loop_end_beats - self.loop_start_beats;
            if self.beat_position >= self.loop_end_beats {
                self.beat_position =
                    self.loop_start_beats + ((self.beat_position - self.loop_start_beats) % span);
            }
        }
        let beats_per_bar =
            f64::from(self.time_sig_num.max(1)) * (4.0 / f64::from(self.time_sig_denom.max(1)));
        if beats_per_bar > 0.0 {
            self.bar_start_beat = (self.beat_position / beats_per_bar).floor() * beats_per_bar;
        }
    }
}
