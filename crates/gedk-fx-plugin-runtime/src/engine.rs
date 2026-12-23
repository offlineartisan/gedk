//! Format-independent DSP engine over [`NativeDsp`].
//!
//! Supports multi-bus / sidechain audio routing, sample-accurate MIDI and parameter
//! sub-block splitting with linear/exponential ramping, full MIDI I/O (NoteOn/Off,
//! CC, pitch bend, channel/poly aftertouch, sustain pedal CC 64, SysEx, MPE, and
//! sample-accurate MIDI output draining), runtime-configurable polyphony with
//! per-voice PRNG seeds, multi-voice telemetry aggregation, clean mono retriggers
//! and sub-block notes, live `pdc_delay`/`ext_tail_size`, bidirectional meters,
//! resources, `gmem`, and `serialize` state.
//!
//! # The MIDI of a block
//!
//! A host calls [`Engine::process_buses`] on its audio thread. The call allocates nothing
//! for the MIDI of the block when the host gives a [`MidiOutList`] of a fixed size:
//!
//! - **The MIDI that the device gets** is a slice of the host, in the order of its
//!   samples. The engine reads it in place, so the slice holds any number of events.
//!   The events of one sample keep the order of the slice. Of a slice that is not in
//!   order, the engine takes the first [`MAX_UNORDERED_MIDI_EVENTS`] events and puts
//!   them in order. It drops the rest and counts them.
//! - **The MIDI that the device sends** goes into a [`MidiOutList`] that the host owns.
//!   The host names its size. The runtime never makes the list larger: it keeps the
//!   events in the order in which the device sent them, drops a message that finds no
//!   room, and counts it.
//! - **The room of the device.** A DSP that gedk generates holds 256 messages and 4096
//!   bytes of the MIDI that reaches it on one sample, and the same of the MIDI that it
//!   sends in one span. A span ends at each event of the block and at the end of each
//!   run of `max_block` frames. The DSP drops a message that finds no room, and the
//!   engine counts it.
//! - **The count.** [`MidiOutList::dropped`] counts each dropped message of the block,
//!   from the list and from the device. After a block with a count above zero, the host
//!   ends the notes that it holds, because the device may have lost a NoteOff.
//! - **A device with no audio output** is a MIDI effect. It has one voice, and
//!   [`Engine::set_max_voices`] gives it no more. It takes each note as the host
//!   sent it, on the sample of the note: no note waits for a gate edge, and the sustain
//!   pedal holds no NoteOff back.
//! - **A device with audio output and one voice** gets the gate rule. A NoteOn on the
//!   sample of a NoteOff waits one sample, and so does a NoteOff on the sample of its own
//!   NoteOn. The gate holds [`MAX_HELD_BACK_NOTES`] notes back at one time. It drops a
//!   further note and counts it.
//!
//! # The parameter changes of a block
//!
//! After [`Engine::prepare`] the engine has room for the parameter changes of one run of
//! `max_block` frames: four for each parameter and one for each frame, and 64 at least.
//! It puts them into the order of their samples in place, and the changes of one sample
//! keep their order. A run with more changes loses no change and allocates nothing: when
//! the room is full, the changes that it holds apply at once, in their order.
//! [`Engine::schedule_param`] holds as many changes with no allocation, and a further one
//! makes its list larger.
//!
//! # What can still allocate
//!
//! These paths can allocate on the thread of the call:
//!
//! - A list from [`MidiOutList::growing`], and [`Engine::run`], which uses one. A run
//!   reports the messages that the device and the gate dropped in
//!   [`Engine::last_midi_dropped`]. The plug-in wrapper reads it and ends the notes that
//!   it sent to its host.
//! - A device behind the dynamic ABI. Its side of the ABI holds a list that grows, and
//!   the count of the messages that its DSP dropped does not cross the ABI. The module
//!   documentation of [`crate::abi`] says more, and gedk issue #385 holds the work.

use std::marker::PhantomData;
use std::sync::Arc;
use std::sync::atomic::AtomicU64;

use crate::link::{PanelLink, latency_from_pdc, tail_from_ext};
use crate::spec::{EffectDescriptor, EffectSpec, NativeDsp, ResourceProvider};

/// Most flattened channels one block can carry without allocating slice tables.
pub const MAX_CHANNELS: usize = 32;
/// Upper bound on runtime voice count.
pub const MAX_VOICES: usize = 64;
/// The most notes that the gate of one voice holds back at one time. The gate drops a
/// further note and counts it in [`MidiOutList::dropped`].
pub const MAX_HELD_BACK_NOTES: usize = 256;
/// The most MIDI events of one block that the engine takes from a list that is not in the
/// order of the samples. The engine drops each later event of such a list and counts it
/// in [`MidiOutList::dropped`]. A list in order has no limit.
pub const MAX_UNORDERED_MIDI_EVENTS: usize = 1024;

/// Transport state passed to [`NativeDsp::set_transport`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct TransportInfo {
    pub tempo: f64,
    /// JSFX `play_state`: `0` stopped, `1` playing, `2` paused, `5` recording, `6` record-paused.
    pub play_state: i32,
    /// Playback position in seconds.
    pub play_position: f64,
    /// Playback position in beats (quarter notes).
    pub beat_position: f64,
    pub ts_num: i32,
    pub ts_denom: i32,
}

impl Default for TransportInfo {
    fn default() -> Self {
        Self {
            tempo: 120.0,
            play_state: 0,
            play_position: 0.0,
            beat_position: 0.0,
            ts_num: 4,
            ts_denom: 4,
        }
    }
}

/// Curve shape for sample-accurate parameter ramping.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum RampCurve {
    #[default]
    Linear,
    Exponential,
}

/// Sample-accurate parameter change or ramp scheduled within a block.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ParamChange {
    /// Sample offset within the current block (`0..frames`).
    pub sample_offset: u32,
    /// 0-based parameter index.
    pub param_index: usize,
    /// Target plain value.
    pub value: f64,
    /// Ramp length in samples (`0` applies immediately at `sample_offset`).
    pub ramp_samples: u32,
    /// Curve shape used when `ramp_samples > 0`.
    pub curve: RampCurve,
}

impl ParamChange {
    /// Creates an immediate step change at `sample_offset`.
    pub const fn step(sample_offset: u32, param_index: usize, value: f64) -> Self {
        Self {
            sample_offset,
            param_index,
            value,
            ramp_samples: 0,
            curve: RampCurve::Linear,
        }
    }

    /// Creates a linear ramp starting at `sample_offset` over `ramp_samples`.
    pub const fn linear(
        sample_offset: u32,
        param_index: usize,
        value: f64,
        ramp_samples: u32,
    ) -> Self {
        Self {
            sample_offset,
            param_index,
            value,
            ramp_samples,
            curve: RampCurve::Linear,
        }
    }

    /// Creates an exponential ramp starting at `sample_offset` over `ramp_samples`.
    pub const fn exponential(
        sample_offset: u32,
        param_index: usize,
        value: f64,
        ramp_samples: u32,
    ) -> Self {
        Self {
            sample_offset,
            param_index,
            value,
            ramp_samples,
            curve: RampCurve::Exponential,
        }
    }
}

/// Typed MIDI event payload supporting full MIDI 1.0, SysEx, and MPE per-channel expression.
#[derive(Debug, Clone, PartialEq)]
pub enum MidiEventData {
    NoteOn {
        channel: u8,
        key: u8,
        /// Velocity normalized to `0.0..=1.0`.
        velocity: f64,
    },
    NoteOff {
        channel: u8,
        key: u8,
        /// Release velocity normalized to `0.0..=1.0`.
        velocity: f64,
    },
    ControlChange {
        channel: u8,
        cc: u8,
        /// Controller value normalized to `0.0..=1.0`.
        value: f64,
    },
    /// Pitch bend normalized to `-1.0..=1.0` (`0.0` is center).
    PitchBend {
        channel: u8,
        value: f64,
    },
    /// Channel aftertouch / pressure normalized to `0.0..=1.0`.
    ChannelAftertouch {
        channel: u8,
        pressure: f64,
    },
    /// Polyphonic key aftertouch normalized to `0.0..=1.0`.
    PolyAftertouch {
        channel: u8,
        key: u8,
        pressure: f64,
    },
    ProgramChange {
        channel: u8,
        program: u8,
    },
    /// MPE per-channel timbre / Y-axis slide (CC 74) normalized to `0.0..=1.0`.
    MpeSlide {
        channel: u8,
        value: f64,
    },
    /// Raw 1..=3-byte MIDI message.
    RawShort {
        status: u8,
        data1: u8,
        data2: u8,
    },
    /// System Exclusive message bytes (including leading `0xF0` / trailing `0xF7` if present).
    SysEx(Vec<u8>),
}

/// Sample-timed incoming MIDI event.
#[derive(Debug, Clone, PartialEq)]
pub struct MidiEvent {
    pub sample_offset: u32,
    pub data: MidiEventData,
}

impl MidiEvent {
    /// Parses raw MIDI 1.0 or SysEx bytes into a [`MidiEvent`].
    pub fn from_raw(sample_offset: u32, bytes: &[u8]) -> Option<Self> {
        let &status = bytes.first()?;
        if status == 0xF0 {
            return Some(Self {
                sample_offset,
                data: MidiEventData::SysEx(bytes.to_vec()),
            });
        }
        let d1 = bytes.get(1).copied().unwrap_or(0);
        let d2 = bytes.get(2).copied().unwrap_or(0);
        let ch = status & 0x0F;
        let data = match status & 0xF0 {
            0x90 if d2 > 0 => MidiEventData::NoteOn {
                channel: ch,
                key: d1 & 0x7F,
                velocity: f64::from(d2 & 0x7F) / 127.0,
            },
            0x90 | 0x80 => MidiEventData::NoteOff {
                channel: ch,
                key: d1 & 0x7F,
                velocity: f64::from(d2 & 0x7F) / 127.0,
            },
            0xA0 => MidiEventData::PolyAftertouch {
                channel: ch,
                key: d1 & 0x7F,
                pressure: f64::from(d2 & 0x7F) / 127.0,
            },
            0xB0 => MidiEventData::ControlChange {
                channel: ch,
                cc: d1 & 0x7F,
                value: f64::from(d2 & 0x7F) / 127.0,
            },
            0xC0 => MidiEventData::ProgramChange {
                channel: ch,
                program: d1 & 0x7F,
            },
            0xD0 => MidiEventData::ChannelAftertouch {
                channel: ch,
                pressure: f64::from(d1 & 0x7F) / 127.0,
            },
            0xE0 => {
                let raw14 = ((u16::from(d2 & 0x7F)) << 7) | u16::from(d1 & 0x7F);
                let norm = (f64::from(raw14) - 8192.0) / 8192.0;
                MidiEventData::PitchBend {
                    channel: ch,
                    value: norm.clamp(-1.0, 1.0),
                }
            }
            _ => MidiEventData::RawShort {
                status,
                data1: d1,
                data2: d2,
            },
        };
        Some(Self {
            sample_offset,
            data,
        })
    }

    /// Encodes a non-SysEx event into raw MIDI `(status, data1, data2)`.
    pub fn to_raw_short(&self) -> Option<(u8, u8, u8)> {
        match &self.data {
            MidiEventData::NoteOn {
                channel,
                key,
                velocity,
            } => {
                let vel = (velocity.clamp(0.0, 1.0) * 127.0).round() as u8;
                let vel = vel.max(1);
                Some((0x90 | (channel & 0x0F), key & 0x7F, vel))
            }
            MidiEventData::NoteOff {
                channel,
                key,
                velocity,
            } => {
                let vel = (velocity.clamp(0.0, 1.0) * 127.0).round() as u8;
                Some((0x80 | (channel & 0x0F), key & 0x7F, vel))
            }
            MidiEventData::ControlChange { channel, cc, value } => {
                let v = (value.clamp(0.0, 1.0) * 127.0).round() as u8;
                Some((0xB0 | (channel & 0x0F), cc & 0x7F, v))
            }
            MidiEventData::MpeSlide { channel, value } => {
                let v = (value.clamp(0.0, 1.0) * 127.0).round() as u8;
                Some((0xB0 | (channel & 0x0F), 74, v))
            }
            MidiEventData::PitchBend { channel, value } => {
                let raw = ((value.clamp(-1.0, 1.0) * 8192.0) + 8192.0)
                    .round()
                    .clamp(0.0, 16383.0) as u16;
                let lsb = (raw & 0x7F) as u8;
                let msb = ((raw >> 7) & 0x7F) as u8;
                Some((0xE0 | (channel & 0x0F), lsb, msb))
            }
            MidiEventData::ChannelAftertouch { channel, pressure } => {
                let p = (pressure.clamp(0.0, 1.0) * 127.0).round() as u8;
                Some((0xD0 | (channel & 0x0F), p, 0))
            }
            MidiEventData::PolyAftertouch {
                channel,
                key,
                pressure,
            } => {
                let p = (pressure.clamp(0.0, 1.0) * 127.0).round() as u8;
                Some((0xA0 | (channel & 0x0F), key & 0x7F, p))
            }
            MidiEventData::ProgramChange { channel, program } => {
                Some((0xC0 | (channel & 0x0F), program & 0x7F, 0))
            }
            MidiEventData::RawShort {
                status,
                data1,
                data2,
            } => Some((*status, *data1, *data2)),
            MidiEventData::SysEx(_) => None,
        }
    }
}

/// Inline MIDI byte payload that avoids heap allocation for messages up to 16 bytes
/// (all short MIDI 1.0 messages and typical short SysEx payloads).
#[derive(Debug, Clone)]
pub enum MidiBytes {
    Inline {
        buf: [u8; MidiBytes::INLINE],
        len: u8,
    },
    Heap(Vec<u8>),
}

impl MidiBytes {
    /// The most bytes of a message that need no memory of their own.
    pub const INLINE: usize = 16;

    /// Builds a [`MidiBytes`] from a byte slice without allocating when `bytes.len() <= 16`.
    pub fn from_slice(bytes: &[u8]) -> Self {
        if bytes.len() <= Self::INLINE {
            let mut buf = [0u8; Self::INLINE];
            buf[..bytes.len()].copy_from_slice(bytes);
            Self::Inline {
                buf,
                len: bytes.len() as u8,
            }
        } else {
            Self::Heap(bytes.to_vec())
        }
    }

    pub fn as_slice(&self) -> &[u8] {
        match self {
            Self::Inline { buf, len } => &buf[..usize::from(*len)],
            Self::Heap(v) => v.as_slice(),
        }
    }
}

impl std::ops::Deref for MidiBytes {
    type Target = [u8];

    fn deref(&self) -> &Self::Target {
        self.as_slice()
    }
}

impl AsRef<[u8]> for MidiBytes {
    fn as_ref(&self) -> &[u8] {
        self.as_slice()
    }
}

impl PartialEq for MidiBytes {
    fn eq(&self, other: &Self) -> bool {
        self.as_slice() == other.as_slice()
    }
}

impl Eq for MidiBytes {}

impl PartialEq<Vec<u8>> for MidiBytes {
    fn eq(&self, other: &Vec<u8>) -> bool {
        self.as_slice() == other.as_slice()
    }
}

impl PartialEq<[u8]> for MidiBytes {
    fn eq(&self, other: &[u8]) -> bool {
        self.as_slice() == other
    }
}

impl<const N: usize> PartialEq<[u8; N]> for MidiBytes {
    fn eq(&self, other: &[u8; N]) -> bool {
        self.as_slice() == other.as_slice()
    }
}

impl From<&[u8]> for MidiBytes {
    fn from(bytes: &[u8]) -> Self {
        Self::from_slice(bytes)
    }
}

impl From<Vec<u8>> for MidiBytes {
    fn from(bytes: Vec<u8>) -> Self {
        if bytes.len() <= Self::INLINE {
            Self::from_slice(&bytes)
        } else {
            Self::Heap(bytes)
        }
    }
}

/// Sample-timed outgoing MIDI event produced by a DSP during processing.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MidiOutEvent {
    pub sample_offset: u32,
    pub bytes: MidiBytes,
}

impl MidiOutEvent {
    /// Creates an outgoing MIDI event without heap allocation for messages up to 16 bytes.
    pub fn from_slice(sample_offset: u32, bytes: &[u8]) -> Self {
        Self {
            sample_offset,
            bytes: MidiBytes::from_slice(bytes),
        }
    }
}

/// The MIDI that a device sends in one block: a list that the host owns.
///
/// The host makes the list off the audio thread, empties it with [`MidiOutList::clear`]
/// before a block, and reads it after the block. The runtime only adds events.
///
/// A list from [`MidiOutList::with_capacity`] has a fixed room. The runtime never makes
/// it larger, and it allocates nothing for it:
///
/// - The list keeps each event in the order in which the device sent it, until the list
///   is full. It drops each later message.
/// - It drops a message of more than [`MidiBytes::INLINE`] bytes, because such a message
///   needs memory of its own.
/// - [`MidiOutList::dropped`] counts the dropped messages of the block.
///
/// A list from [`MidiOutList::growing`] keeps every message, and it allocates when it has
/// no room. It is for a test and for a tool with no audio thread.
///
/// The list reads as a slice of [`MidiOutEvent`].
#[derive(Debug)]
pub struct MidiOutList {
    events: Vec<MidiOutEvent>,
    /// The room of a list of a fixed size, in events. `None` for a list that grows.
    room: Option<usize>,
    dropped: u32,
}

impl MidiOutList {
    /// Makes a list with a fixed room for `events` events. Call it off the audio thread.
    pub fn with_capacity(events: usize) -> Self {
        Self {
            events: Vec::with_capacity(events),
            room: Some(events),
            dropped: 0,
        }
    }

    /// Makes a list that starts with room for `events` events and grows past it.
    pub fn growing(events: usize) -> Self {
        Self {
            events: Vec::with_capacity(events),
            room: None,
            dropped: 0,
        }
    }

    /// Empties the list and sets the count of dropped messages to zero.
    pub fn clear(&mut self) {
        self.events.clear();
        self.dropped = 0;
    }

    /// The number of events that the list holds with no allocation. For a list of a
    /// fixed size it is the size that the host named.
    pub fn capacity(&self) -> usize {
        self.room.unwrap_or(self.events.capacity())
    }

    /// The number of messages that were dropped since the last [`MidiOutList::clear`].
    ///
    /// It counts each message that the device sent with no room in this list or in the
    /// device, each message of the host that found no room in the device, and each event
    /// past [`MAX_UNORDERED_MIDI_EVENTS`] of a list of the host that is not in order. After
    /// a block with a count above zero, the notes of the host and of the device may differ.
    pub fn dropped(&self) -> u32 {
        self.dropped
    }

    /// Adds one event, or drops the message and counts it. Returns whether the list
    /// keeps the event.
    pub fn push(&mut self, sample_offset: u32, bytes: &[u8]) -> bool {
        let keeps = match self.room {
            Some(room) => self.events.len() < room && bytes.len() <= MidiBytes::INLINE,
            None => true,
        };
        if keeps {
            self.events
                .push(MidiOutEvent::from_slice(sample_offset, bytes));
            true
        } else {
            self.add_dropped(1);
            false
        }
    }

    /// Counts `count` messages that were dropped before they reached this list.
    pub fn add_dropped(&mut self, count: u32) {
        self.dropped = self.dropped.saturating_add(count);
    }
}

impl std::ops::Deref for MidiOutList {
    type Target = [MidiOutEvent];

    fn deref(&self) -> &Self::Target {
        &self.events
    }
}

impl<'a> IntoIterator for &'a MidiOutList {
    type Item = &'a MidiOutEvent;
    type IntoIter = std::slice::Iter<'a, MidiOutEvent>;

    fn into_iter(self) -> Self::IntoIter {
        self.events.iter()
    }
}

/// Multi-bus audio, MIDI, transport, and parameter automation context for one process block.
pub struct ProcessContext<'a> {
    /// Input audio buses: `input_buses[bus][channel][sample]`. Bus 0 is main; 1.. are aux/sidechain.
    pub input_buses: &'a [&'a [&'a [f64]]],
    /// Output audio buses: `output_buses[bus][channel][sample]`. Bus 0 is main; 1.. are aux outputs.
    pub output_buses: &'a mut [&'a mut [&'a mut [f64]]],
    /// Number of frames to process.
    pub frames: usize,
    /// Host transport state at frame 0 of this block.
    pub transport: TransportInfo,
    /// Sample-ordered incoming MIDI events for this block.
    pub midi_in: &'a [MidiEvent],
    /// The MIDI that the device sends in this block. The host owns the list and empties
    /// it before the block. See [`MidiOutList`] for its room and for the dropped messages.
    pub midi_out: &'a mut MidiOutList,
    /// Sample-accurate parameter changes and ramps for this block.
    pub param_changes: &'a [ParamChange],
}

#[derive(Debug, Clone, Copy)]
struct ActiveRamp {
    active: bool,
    start: f64,
    target: f64,
    elapsed: u32,
    total: u32,
    /// Current recursive state value (linear/pos-exp) or decaying `exp(-K * t)` term.
    state: f64,
    /// Per-sample additive delta (linear), multiplicative factor (pos-exp), or `exp(-K/total)`.
    step_coeff: f64,
    /// Precomputed `(target - start) / (1 - exp(-K))` for zero/negative exponential ramps.
    scale: f64,
    mode: ActiveRampMode,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ActiveRampMode {
    Linear,
    ExpPos,
    ExpShaped,
}

impl Default for ActiveRamp {
    fn default() -> Self {
        Self {
            active: false,
            start: 0.0,
            target: 0.0,
            elapsed: 0,
            total: 0,
            state: 0.0,
            step_coeff: 0.0,
            scale: 0.0,
            mode: ActiveRampMode::Linear,
        }
    }
}

impl ActiveRamp {
    fn new(start: f64, target: f64, total: u32, curve: RampCurve) -> Self {
        let total_f = f64::from(total.max(1));
        match curve {
            RampCurve::Linear => Self {
                active: true,
                start,
                target,
                elapsed: 0,
                total,
                state: start,
                step_coeff: (target - start) / total_f,
                scale: 0.0,
                mode: ActiveRampMode::Linear,
            },
            RampCurve::Exponential if start > 0.0 && target > 0.0 => Self {
                active: true,
                start,
                target,
                elapsed: 0,
                total,
                state: start,
                step_coeff: (target / start).powf(1.0 / total_f),
                scale: 0.0,
                mode: ActiveRampMode::ExpPos,
            },
            RampCurve::Exponential => {
                // Smooth normalized exponential curve safe for zero and negative ranges:
                // start + (target - start) * (1 - exp(-K * t)) / (1 - exp(-K)).
                const K: f64 = 5.0;
                let denom = 1.0 - (-K).exp();
                Self {
                    active: true,
                    start,
                    target,
                    elapsed: 0,
                    total,
                    state: 1.0,
                    step_coeff: (-K / total_f).exp(),
                    scale: (target - start) / denom,
                    mode: ActiveRampMode::ExpShaped,
                }
            }
        }
    }

    #[inline]
    fn step(&mut self) -> f64 {
        self.elapsed = self.elapsed.saturating_add(1);
        if self.elapsed >= self.total || self.total == 0 {
            self.active = false;
            return self.target;
        }
        match self.mode {
            ActiveRampMode::Linear => {
                self.state += self.step_coeff;
                self.state
            }
            ActiveRampMode::ExpPos => {
                self.state *= self.step_coeff;
                self.state
            }
            ActiveRampMode::ExpShaped => {
                self.state *= self.step_coeff;
                self.start + self.scale * (1.0 - self.state)
            }
        }
    }
}

/// The MIDI events of one block, in the order of their samples.
///
/// A list of the host that is in order is read in place, so it holds any number of
/// events. For a list that is not in order, `places` holds the places of its first
/// [`MAX_UNORDERED_MIDI_EVENTS`] events in the order of their samples: the engine sorts
/// them one time for the block, in a list that it prepared.
#[derive(Clone, Copy)]
struct MidiOrder<'a> {
    events: &'a [MidiEvent],
    places: Option<&'a [u32]>,
}

impl<'a> MidiOrder<'a> {
    fn len(&self) -> usize {
        self.places.map_or(self.events.len(), <[u32]>::len)
    }

    fn get(&self, index: usize) -> &'a MidiEvent {
        match self.places {
            Some(places) => &self.events[places[index] as usize],
            None => &self.events[index],
        }
    }

    /// The index of the first event on sample `sample` or later.
    fn first_from(&self, sample: usize) -> usize {
        let (mut low, mut high) = (0, self.len());
        while low < high {
            let middle = low + (high - low) / 2;
            if (self.get(middle).sample_offset as usize) < sample {
                low = middle + 1;
            } else {
                high = middle;
            }
        }
        low
    }
}

/// The MIDI events of one chunk of a block, in the order of their samples. The events of
/// one sample keep the order of the list.
struct ChunkMidi<'a> {
    order: MidiOrder<'a>,
    chunk_start: usize,
    /// The next event to read, and the end of the events of the chunk.
    cursor: usize,
    end: usize,
}

impl<'a> ChunkMidi<'a> {
    fn new(order: MidiOrder<'a>, chunk_start: usize, chunk_len: usize) -> Self {
        Self {
            order,
            chunk_start,
            cursor: order.first_from(chunk_start),
            end: order.first_from(chunk_start + chunk_len),
        }
    }

    /// The sample in the chunk of the next event to read.
    fn next_offset(&self) -> Option<usize> {
        (self.cursor < self.end)
            .then(|| self.order.get(self.cursor).sample_offset as usize - self.chunk_start)
    }

    /// The next event of sample `pos`. The caller asks for each sample that has an
    /// event, in rising order, until this returns `None`.
    fn next_at(&mut self, pos: usize) -> Option<&'a MidiEvent> {
        let offset = self.next_offset()?;
        (offset <= pos).then(|| {
            self.cursor += 1;
            self.order.get(self.cursor - 1)
        })
    }

    /// The first sample after `pos` that has an event.
    fn next_offset_after(&self, pos: usize) -> Option<usize> {
        self.next_offset().filter(|&offset| offset > pos)
    }
}

#[derive(Debug, Clone, Copy)]
enum DeferredMonoEvent {
    NoteOn { channel: u8, key: u8, velocity: f64 },
    NoteOff { channel: u8, key: u8, velocity: f64 },
}

struct Voice<D> {
    dsp: D,
    key: i32,
    channel: u8,
    gate: bool,
    sustained: bool,
    age: u64,
}

#[derive(Clone)]
struct CachedBytesResource {
    name: String,
    data: Vec<u8>,
}

#[derive(Clone)]
struct CachedAudioResource {
    name: String,
    channels: usize,
    sample_rate: f64,
    interleaved: Vec<f64>,
}

/// Builds the [`PanelLink`] for an effect initialized with its default parameter values.
pub fn new_link<S: EffectSpec>() -> Arc<PanelLink> {
    let defaults: Vec<f64> = S::PARAMS.iter().map(|p| p.default).collect();
    let lens: Vec<usize> = S::DISPLAYS.iter().map(|d| d.len).collect();
    Arc::new(PanelLink::new(
        &defaults,
        S::METERS.len(),
        &lens,
        S::LATENCY,
        S::TAIL,
    ))
}

/// One running instance of a native gedk effect.
pub struct Engine<S: EffectSpec> {
    descriptor: EffectDescriptor,
    voices: Vec<Voice<S::Dsp>>,
    voice_count: usize,
    poly: bool,
    values: Vec<f64>,
    ramps: Vec<ActiveRamp>,
    scheduled_params: Vec<ParamChange>,
    cc_values: Vec<(usize, f64)>,
    sustain_down: [bool; 16],
    deferred_mono: Vec<(usize, DeferredMonoEvent)>,
    /// The places of the events of a MIDI list that is not in order, in the order of
    /// their samples. It has room for [`MAX_UNORDERED_MIDI_EVENTS`] places.
    midi_places: Vec<u32>,
    /// The MIDI messages that the engine dropped in this block, before the list of the
    /// host takes the count.
    midi_dropped: u32,
    ins: Vec<Vec<f64>>,
    outs: Vec<Vec<f64>>,
    display_scratch: Vec<Vec<f64>>,
    /// The parameter changes of the active chunk, each with its place in the order in
    /// which the engine got it. It has room for `param_change_room` changes.
    chunk_param_changes: Vec<(u32, ParamChange)>,
    /// The parameter changes that one chunk holds with no allocation: four for each
    /// parameter and one for each frame of the block, and 64 at least.
    param_change_room: usize,
    /// Cached pending MIDI events queued through legacy `Engine::midi`/`note_on`/`note_off`.
    queued_midi: Vec<MidiEvent>,
    /// Outgoing MIDI captured by legacy `Engine::run`.
    last_midi_out: MidiOutList,
    transport: TransportInfo,
    sample_rate: f64,
    max_block: usize,
    age: u64,
    /// Last restored `serialize` state (packed little-endian `f64`s).
    pending_state: Option<Vec<f64>>,
    /// True until the first block after a restore so repeated host resets preserve state.
    pending_armed: bool,
    /// Cached resources applied to newly allocated voices.
    cached_bytes_resources: Vec<CachedBytesResource>,
    cached_audio_resources: Vec<CachedAudioResource>,
    gmem: Option<Arc<Vec<AtomicU64>>>,
    /// Whether `process_buses` / `run` automatically drains pending panel parameter edits.
    auto_sync_panel_params: bool,
    dsp_has_dynamic_pdc: bool,
    dsp_has_dynamic_tail: bool,
    live_latency: u32,
    live_tail: u32,
    link: Arc<PanelLink>,
    _spec: PhantomData<S>,
}

impl<S: EffectSpec> Engine<S> {
    /// Whether the DSP gives audio. A device with no audio output is a MIDI effect.
    const HAS_AUDIO_OUTPUT: bool = S::Dsp::NUM_OUTPUTS > 0;

    /// The parameter changes that one chunk of `max_block` frames holds with no
    /// allocation, and that wait in [`Engine::schedule_param`] with none.
    fn param_change_room(max_block: usize) -> usize {
        (4 * S::PARAMS.len() + max_block).max(64)
    }

    pub fn new(link: Arc<PanelLink>) -> Self {
        // A device with no audio output handles each event in one place, so it has one voice.
        let voice_count = if Self::HAS_AUDIO_OUTPUT {
            S::NVOICES.map_or(1, |n| n as usize).clamp(1, MAX_VOICES)
        } else {
            1
        };
        let param_count = S::PARAMS.len();
        let display_scratch = S::DISPLAYS.iter().map(|d| vec![0.0; d.len]).collect();
        Self {
            descriptor: EffectDescriptor::from_spec::<S>(),
            voices: Vec::new(),
            voice_count,
            poly: S::NVOICES.is_some() && voice_count > 1,
            values: S::PARAMS.iter().map(|p| p.default).collect(),
            ramps: vec![ActiveRamp::default(); param_count],
            scheduled_params: Vec::with_capacity(Self::param_change_room(0)),
            cc_values: Vec::with_capacity(param_count),
            sustain_down: [false; 16],
            // A device with no audio output has no gate, so it holds no note back.
            deferred_mono: Vec::with_capacity(if Self::HAS_AUDIO_OUTPUT {
                MAX_HELD_BACK_NOTES
            } else {
                0
            }),
            midi_places: Vec::with_capacity(MAX_UNORDERED_MIDI_EVENTS),
            midi_dropped: 0,
            ins: Vec::new(),
            outs: Vec::new(),
            display_scratch,
            chunk_param_changes: Vec::with_capacity(Self::param_change_room(0)),
            param_change_room: Self::param_change_room(0),
            queued_midi: Vec::with_capacity(64),
            last_midi_out: MidiOutList::growing(64),
            transport: TransportInfo::default(),
            sample_rate: 0.0,
            max_block: 0,
            age: 0,
            pending_state: None,
            pending_armed: false,
            cached_bytes_resources: Vec::new(),
            cached_audio_resources: Vec::new(),
            gmem: None,
            auto_sync_panel_params: true,
            dsp_has_dynamic_pdc: false,
            dsp_has_dynamic_tail: false,
            live_latency: S::LATENCY,
            live_tail: S::TAIL,
            link,
            _spec: PhantomData,
        }
    }

    pub fn descriptor(&self) -> &EffectDescriptor {
        &self.descriptor
    }

    pub fn link(&self) -> &Arc<PanelLink> {
        &self.link
    }

    /// Configures whether the engine automatically applies unacknowledged panel edits from
    /// [`PanelLink`] at the start of each block. Format wrappers that round-trip gestures
    /// through host automation (such as nih-plug and LV2) set this to `false`.
    pub fn set_auto_sync_panel_params(&mut self, enabled: bool) {
        self.auto_sync_panel_params = enabled;
    }

    pub fn sample_rate(&self) -> f64 {
        self.sample_rate
    }

    pub fn max_block(&self) -> usize {
        self.max_block
    }

    pub fn max_voices(&self) -> usize {
        self.voice_count
    }

    /// Reconfigures runtime polyphony up to [`MAX_VOICES`]. Call off the audio thread.
    ///
    /// A device with no audio output keeps its one voice, and the call changes nothing.
    /// Such a device handles each MIDI event in one place: voices would send its events
    /// in the order of the voices, and they would hold a NoteOff back under the pedal.
    pub fn set_max_voices(&mut self, voices: usize) {
        if !Self::HAS_AUDIO_OUTPUT {
            return;
        }
        let count = voices.clamp(1, MAX_VOICES);
        self.voice_count = count;
        self.poly = count > 1;
        if self.sample_rate <= 0.0 {
            return;
        }
        if count < self.voices.len() {
            self.voices.truncate(count);
        } else {
            while self.voices.len() < count {
                let idx = self.voices.len() as u32;
                let voice = self.build_voice(idx, self.sample_rate);
                self.voices.push(voice);
            }
        }
    }

    fn build_voice(&self, voice_index: u32, sample_rate: f64) -> Voice<S::Dsp> {
        let mut dsp = S::Dsp::new();
        dsp.set_voice_seed(voice_index);
        if let Some(gmem) = &self.gmem {
            dsp.set_gmem(Some(gmem.clone()));
        }
        for r in &self.cached_bytes_resources {
            dsp.load_resource_bytes(&r.name, &r.data);
        }
        for r in &self.cached_audio_resources {
            dsp.load_audio_resource(&r.name, r.channels, r.sample_rate, &r.interleaved);
        }
        for (i, &val) in self.values.iter().enumerate() {
            dsp.set_param(i, val);
        }
        dsp.init(sample_rate);
        for (i, &val) in self.values.iter().enumerate() {
            dsp.set_param(i, val);
        }
        dsp.apply_sliders();
        if self.pending_armed
            && let Some(state) = &self.pending_state
        {
            dsp.serialize_load(state);
        }
        Voice {
            dsp,
            key: -1,
            channel: 0,
            gate: false,
            sustained: false,
            age: 0,
        }
    }

    /// Allocates voices and scratch buffers. Call off the audio thread.
    pub fn prepare(&mut self, sample_rate: f64, max_block: usize) {
        let max_block = max_block.max(1);
        let rebuild = self.voices.len() != self.voice_count || sample_rate != self.sample_rate;
        self.sample_rate = sample_rate;
        self.max_block = max_block;
        let n_in = S::Dsp::NUM_INPUTS.min(MAX_CHANNELS);
        let n_out = S::Dsp::NUM_OUTPUTS.min(MAX_CHANNELS);
        self.ins = vec![vec![0.0; max_block]; n_in];
        self.outs = vec![vec![0.0; max_block]; n_out];
        if rebuild {
            self.voices = (0..self.voice_count)
                .map(|i| self.build_voice(i as u32, sample_rate))
                .collect();
        }
        self.reset();
        self.param_change_room = Self::param_change_room(max_block);
        self.chunk_param_changes = Vec::with_capacity(self.param_change_room);
        self.scheduled_params.reserve(self.param_change_room);
    }

    /// Resets every voice, clears active notes/ramps, and re-applies parameters and pending state.
    pub fn reset(&mut self) {
        let sr = self.sample_rate;
        for (idx, v) in self.voices.iter_mut().enumerate() {
            v.dsp.set_voice_seed(idx as u32);
            if sr > 0.0 {
                v.dsp.init(sr);
            }
            v.dsp.reset();
            v.key = -1;
            v.channel = 0;
            v.gate = false;
            v.sustained = false;
            v.age = 0;
        }
        self.age = 0;
        self.sustain_down = [false; 16];
        self.deferred_mono.clear();
        self.midi_dropped = 0;
        self.queued_midi.clear();
        self.last_midi_out.clear();
        self.scheduled_params.clear();
        for ramp in &mut self.ramps {
            ramp.active = false;
        }
        for i in 0..self.values.len() {
            let value = self.values[i];
            for v in &mut self.voices {
                v.dsp.set_param(i, value);
            }
            self.link.set_param_from_host(i, value);
        }
        for v in &mut self.voices {
            v.dsp.apply_sliders();
        }
        if self.pending_armed
            && let Some(state) = &self.pending_state
        {
            for v in &mut self.voices {
                v.dsp.serialize_load(state);
            }
        }
        self.update_live_latency_and_tail();
    }

    /// Loads raw bytes for one named resource into every voice and caches it for future voices.
    pub fn load_resource_bytes(&mut self, name: &str, data: &[u8]) {
        for v in &mut self.voices {
            v.dsp.load_resource_bytes(name, data);
        }
        self.cached_bytes_resources.push(CachedBytesResource {
            name: name.to_string(),
            data: data.to_vec(),
        });
    }

    /// Loads decoded audio samples for one named resource into every voice and caches it for future voices.
    pub fn load_audio_resource(
        &mut self,
        name: &str,
        channels: usize,
        sample_rate: f64,
        interleaved: &[f64],
    ) {
        for v in &mut self.voices {
            v.dsp
                .load_audio_resource(name, channels, sample_rate, interleaved);
        }
        self.cached_audio_resources.push(CachedAudioResource {
            name: name.to_string(),
            channels,
            sample_rate,
            interleaved: interleaved.to_vec(),
        });
    }

    /// Loads all declared [`EffectSpec::RESOURCES`] from `provider` into every voice.
    pub fn load_resources(&mut self, provider: &mut dyn ResourceProvider) {
        for &name in S::RESOURCES {
            if let Some(audio) = provider.load_audio(name) {
                self.load_audio_resource(
                    name,
                    audio.channels,
                    audio.sample_rate,
                    &audio.interleaved,
                );
            } else if let Some(bytes) = provider.load_bytes(name) {
                self.load_resource_bytes(name, &bytes);
            }
        }
    }

    /// Attaches a shared `gmem` atomic buffer to every voice.
    pub fn set_gmem(&mut self, gmem: Option<Arc<Vec<AtomicU64>>>) {
        for v in &mut self.voices {
            v.dsp.set_gmem(gmem.clone());
        }
        self.gmem = gmem;
    }

    /// Sets the transport used by convenience [`Engine::run`] calls.
    pub fn set_transport(&mut self, transport: TransportInfo) {
        self.transport = transport;
    }

    /// Current value of user parameter `index`.
    pub fn param(&self, index: usize) -> Option<f64> {
        self.values.get(index).copied()
    }

    fn apply_param_internal(&mut self, index: usize, value: f64, mirror_to_link: bool) {
        let Some(slot) = self.values.get_mut(index) else {
            return;
        };
        *slot = value;
        if let Some(ramp) = self.ramps.get_mut(index) {
            ramp.active = false;
        }
        for v in &mut self.voices {
            v.dsp.set_param(index, value);
        }
        if mirror_to_link {
            self.link.set_param_from_host(index, value);
        }
    }

    /// Sets user parameter `index` when it changed, mirroring to [`PanelLink`] without
    /// clobbering any concurrent unacknowledged panel edit.
    pub fn set_param(&mut self, index: usize, value: f64) {
        if self.values.get(index).is_some_and(|v| *v != value) {
            self.apply_param_internal(index, value, true);
        }
    }

    /// Sets user parameter `index`, smoothing linearly over [`ParamSpec::smooth_ms`] when positive.
    pub fn set_param_smoothed(&mut self, index: usize, value: f64) {
        let Some(&current) = self.values.get(index) else {
            return;
        };
        if current == value {
            return;
        }
        let smooth_ms = S::PARAMS.get(index).map_or(0.0, |p| p.smooth_ms);
        if smooth_ms > 0.0 && self.sample_rate > 0.0 {
            let samples = ((smooth_ms * 0.001) * self.sample_rate).round().max(1.0) as u32;
            self.schedule_param(ParamChange::linear(0, index, value, samples));
        } else {
            self.apply_param_internal(index, value, true);
        }
    }

    /// Schedules a sample-accurate parameter change or ramp for the next block.
    ///
    /// After [`Engine::prepare`] the engine holds four changes for each parameter and one
    /// for each frame of its block with no allocation. A further change makes the list
    /// larger, so a host with more of them calls this off the audio thread.
    pub fn schedule_param(&mut self, change: ParamChange) {
        if change.param_index < self.values.len() {
            self.scheduled_params.push(change);
        }
    }

    /// Syncs panel-written meter probes back into every DSP voice before processing.
    pub fn sync_panel_meters_to_dsp(&mut self) {
        for i in 0..self.link.meter_count() {
            if let Some(val) = self.link.take_panel_meter_write(i) {
                for v in &mut self.voices {
                    v.dsp.write_meter(i, val);
                }
            }
        }
    }

    /// Syncs pending panel parameter edits from [`PanelLink`] into the engine.
    pub fn sync_panel_params_to_dsp(&mut self) {
        for i in 0..self.values.len() {
            if let Some(val) = self.link.take_panel_edit(i) {
                self.apply_param_internal(i, val, false);
            }
        }
    }

    /// Queues a note-on event at sample offset 0 for the next [`Engine::run`].
    pub fn note_on(&mut self, key: u8, velocity: f64) {
        self.queued_midi.push(MidiEvent {
            sample_offset: 0,
            data: MidiEventData::NoteOn {
                channel: 0,
                key,
                velocity,
            },
        });
    }

    /// Queues a note-off event at sample offset 0 for the next [`Engine::run`].
    pub fn note_off(&mut self, key: u8) {
        self.queued_midi.push(MidiEvent {
            sample_offset: 0,
            data: MidiEventData::NoteOff {
                channel: 0,
                key,
                velocity: 0.0,
            },
        });
    }

    /// Queues a MIDI CC event (`value` normalized `0..=1`) for the next [`Engine::run`].
    pub fn control_change(&mut self, cc: u8, value: f64) {
        self.queued_midi.push(MidiEvent {
            sample_offset: 0,
            data: MidiEventData::ControlChange {
                channel: 0,
                cc,
                value,
            },
        });
    }

    /// Queues a raw MIDI 1.0 or SysEx message at sample offset 0 for the next [`Engine::run`].
    pub fn midi(&mut self, bytes: &[u8]) {
        if let Some(ev) = MidiEvent::from_raw(0, bytes) {
            self.queued_midi.push(ev);
        }
    }

    /// Queues a sample-timed [`MidiEvent`] for the next [`Engine::run`], preserving its `sample_offset`.
    pub fn push_midi_event(&mut self, event: MidiEvent) {
        self.queued_midi.push(event);
    }

    /// Outgoing MIDI events captured during the last [`Engine::run`].
    pub fn last_midi_out(&self) -> &[MidiOutEvent] {
        &self.last_midi_out
    }

    /// The count of the MIDI messages that the last [`Engine::run`] dropped.
    ///
    /// The list of a run keeps every message that reaches it. The device and the gate of
    /// a voice have a fixed room, and each drops a message that finds none. A count above
    /// zero can mean a lost NoteOff, so the caller ends the notes that it sent on.
    pub fn last_midi_dropped(&self) -> u32 {
        self.last_midi_out.dropped()
    }

    /// Input scratch for flattened channel `ch`, valid for the next [`Engine::run`].
    pub fn input_mut(&mut self, ch: usize) -> Option<&mut [f64]> {
        self.ins.get_mut(ch).map(|c| c.as_mut_slice())
    }

    /// Output of flattened channel `ch` from the last [`Engine::run`].
    pub fn output(&self, ch: usize) -> Option<&[f64]> {
        self.outs.get(ch).map(|c| c.as_slice())
    }

    pub fn num_inputs(&self) -> usize {
        self.ins.len()
    }

    pub fn num_outputs(&self) -> usize {
        self.outs.len()
    }

    /// Live latency in samples queried from the DSP `pdc_delay()`, falling back to `S::LATENCY`.
    pub fn latency_samples(&self) -> u32 {
        self.live_latency
    }

    /// Live tail in samples queried from the DSP `ext_tail_size()` (`u32::MAX` = infinite).
    pub fn tail_samples(&self) -> u32 {
        self.live_tail
    }

    fn update_live_latency_and_tail(&mut self) {
        let mut max_pdc = 0.0_f64;
        let mut saw_infinite_tail = false;
        let mut max_tail = 0.0_f64;
        for v in &self.voices {
            let pdc = v.dsp.pdc_delay();
            if pdc.is_finite() && pdc > max_pdc {
                max_pdc = pdc;
            }
            let tail = v.dsp.ext_tail_size();
            if tail == -1.0 {
                saw_infinite_tail = true;
            } else if tail.is_finite() && tail > max_tail {
                max_tail = tail;
            }
        }
        if max_pdc > 0.0 {
            self.dsp_has_dynamic_pdc = true;
        }
        if saw_infinite_tail || max_tail > 0.0 {
            self.dsp_has_dynamic_tail = true;
        }
        self.live_latency = if self.dsp_has_dynamic_pdc {
            latency_from_pdc(Some(max_pdc))
        } else {
            S::LATENCY
        };
        self.live_tail = if self.dsp_has_dynamic_tail {
            if saw_infinite_tail {
                u32::MAX
            } else {
                tail_from_ext(Some(max_tail))
            }
        } else {
            S::TAIL
        };
        self.link.set_latency_samples(self.live_latency);
        self.link.set_tail_samples(self.live_tail);
    }

    fn allocate_voice_slot(&mut self, channel: u8, key: u8) -> usize {
        if !self.poly || self.voices.len() <= 1 {
            return 0;
        }
        if let Some(i) = self
            .voices
            .iter()
            .position(|v| v.gate && v.key == i32::from(key) && v.channel == channel)
        {
            return i;
        }
        if let Some(i) = self
            .voices
            .iter()
            .enumerate()
            .filter(|(_, v)| !v.gate)
            .min_by_key(|(_, v)| v.age)
            .map(|(i, _)| i)
        {
            return i;
        }
        self.voices
            .iter()
            .enumerate()
            .min_by_key(|(_, v)| v.age)
            .map_or(0, |(i, _)| i)
    }

    fn deliver_note_on(&mut self, channel: u8, key: u8, velocity: f64) {
        let slot = self.allocate_voice_slot(channel, key);
        self.age += 1;
        let vel7 = (velocity.clamp(0.0, 1.0) * 127.0).round().max(1.0) as u8;
        if let Some(v) = self.voices.get_mut(slot) {
            v.key = i32::from(key);
            v.channel = channel & 0x0F;
            v.gate = true;
            v.sustained = false;
            v.age = self.age;
            v.dsp
                .push_midi_short(0, 0x90 | (channel & 0x0F), key & 0x7F, vel7);
        }
    }

    fn deliver_note_off(&mut self, channel: u8, key: u8, velocity: f64) {
        let ch = channel & 0x0F;
        let vel7 = (velocity.clamp(0.0, 1.0) * 127.0).round() as u8;
        if self.sustain_down[usize::from(ch)] {
            for v in &mut self.voices {
                if v.gate && v.key == i32::from(key) && (!self.poly || v.channel == ch) {
                    v.sustained = true;
                }
            }
            return;
        }
        if !self.poly || self.voices.len() <= 1 {
            if let Some(v) = self.voices.first_mut() {
                if v.gate && v.key == i32::from(key) {
                    v.gate = false;
                    v.sustained = false;
                }
                v.dsp.push_midi_short(0, 0x80 | ch, key & 0x7F, vel7);
            }
            return;
        }
        for v in &mut self.voices {
            if v.gate && v.key == i32::from(key) && v.channel == ch {
                v.gate = false;
                v.sustained = false;
                v.dsp.push_midi_short(0, 0x80 | ch, key & 0x7F, vel7);
            }
        }
    }

    fn release_sustained_voices(&mut self, channel: u8) {
        let ch = channel & 0x0F;
        for v in &mut self.voices {
            if v.sustained && (!self.poly || v.channel == ch) {
                v.sustained = false;
                v.gate = false;
                let key = (v.key.max(0) as u8) & 0x7F;
                v.dsp.push_midi_short(0, 0x80 | ch, key, 0);
            }
        }
    }

    fn apply_cc_bindings(&mut self, cc: u8, norm_value: f64) {
        for (i, p) in S::PARAMS.iter().enumerate() {
            if p.midi_cc == Some(cc) {
                let mapped = p.min + (p.max - p.min) * norm_value.clamp(0.0, 1.0);
                self.apply_param_internal(i, mapped, true);
                if let Some(slot) = self.cc_values.iter_mut().find(|(idx, _)| *idx == i) {
                    slot.1 = mapped;
                } else if self.cc_values.len() < self.cc_values.capacity() {
                    self.cc_values.push((i, mapped));
                }
            }
        }
    }

    fn dispatch_channel_expression(&mut self, channel: u8, status: u8, d1: u8, d2: u8) {
        let ch = channel & 0x0F;
        if !self.poly || self.voices.len() <= 1 {
            if let Some(v) = self.voices.first_mut() {
                v.dsp.push_midi_short(0, status, d1, d2);
            }
            return;
        }
        // MPE lower-zone master channel 0 broadcasts to all voices; member channels route per-channel.
        let mut routed = false;
        for v in &mut self.voices {
            if v.channel == ch {
                v.dsp.push_midi_short(0, status, d1, d2);
                routed = true;
            }
        }
        if !routed || ch == 0 {
            for v in &mut self.voices {
                if v.channel != ch {
                    v.dsp.push_midi_short(0, status, d1, d2);
                }
            }
        }
    }

    /// Whether this device takes each note as the host sent it, on the sample of the note.
    ///
    /// A device with no audio output is a MIDI effect. It has no voice that a listener
    /// hears, so the rules of a voice do not apply to it: no note waits for a gate edge,
    /// and the sustain pedal holds no NoteOff back. The device after it applies them.
    ///
    /// Such a device has one voice, and [`Engine::set_max_voices`] gives it no more.
    fn takes_raw_notes(&self) -> bool {
        !Self::HAS_AUDIO_OUTPUT
    }

    /// Whether the one voice of this device gets the gate rule of an instrument: a NoteOn
    /// on the sample of a NoteOff waits one sample, and so does a NoteOff on the sample of
    /// its own NoteOn. The voice then reads a gate that falls and rises.
    fn has_one_voice_gate(&self) -> bool {
        !self.takes_raw_notes() && !self.poly && self.voices.len() == 1
    }

    /// Puts the MIDI of one block into the order of its samples, one time for the block.
    ///
    /// Returns the list of the places, which leaves the engine for the time of the block,
    /// and whether the block reads it. A list in order needs no places. Of a list that is
    /// not in order, the engine takes the first [`MAX_UNORDERED_MIDI_EVENTS`] events, and
    /// it drops the rest and counts them. So the cost of a block has a bound, and the
    /// block allocates nothing.
    fn order_midi(&mut self, midi_in: &[MidiEvent]) -> (Vec<u32>, bool) {
        let mut places = std::mem::take(&mut self.midi_places);
        places.clear();
        if midi_in.is_sorted_by_key(|event| event.sample_offset) {
            return (places, false);
        }
        let taken = midi_in.len().min(MAX_UNORDERED_MIDI_EVENTS);
        places.extend(0..taken as u32);
        // The place is part of the key, so the events of one sample keep their order.
        places.sort_unstable_by_key(|&place| (midi_in[place as usize].sample_offset, place));
        let past_the_limit = u32::try_from(midi_in.len() - taken).unwrap_or(u32::MAX);
        self.midi_dropped = self.midi_dropped.saturating_add(past_the_limit);
        (places, true)
    }

    /// Holds a note back for `delay` samples, for the gate of one voice. The queue has a
    /// fixed room. A note that finds no room is dropped and counted.
    fn hold_back(&mut self, delay: usize, event: DeferredMonoEvent) {
        if self.deferred_mono.len() < MAX_HELD_BACK_NOTES {
            self.deferred_mono.push((delay, event));
        } else {
            self.midi_dropped = self.midi_dropped.saturating_add(1);
        }
    }

    fn apply_midi_event(
        &mut self,
        event: &MidiEvent,
        mono_note_on_at_pos: &mut bool,
        mono_note_off_at_pos: &mut bool,
    ) {
        if self.takes_raw_notes()
            && matches!(
                event.data,
                MidiEventData::NoteOn { .. } | MidiEventData::NoteOff { .. }
            )
        {
            if let Some((status, data1, data2)) = event.to_raw_short() {
                for v in &mut self.voices {
                    v.dsp.push_midi_short(0, status, data1, data2);
                }
            }
            return;
        }
        let is_mono = self.has_one_voice_gate();
        match &event.data {
            MidiEventData::NoteOn {
                channel,
                key,
                velocity,
            } => {
                if is_mono && *mono_note_off_at_pos {
                    // Back-to-back same-sample NoteOff + NoteOn: hold NoteOn by 1 sample so
                    // the mono voice observes a clean falling and rising gate edge.
                    self.hold_back(
                        1,
                        DeferredMonoEvent::NoteOn {
                            channel: *channel,
                            key: *key,
                            velocity: *velocity,
                        },
                    );
                    return;
                }
                if is_mono {
                    *mono_note_on_at_pos = true;
                }
                self.deliver_note_on(*channel, *key, *velocity);
            }
            MidiEventData::NoteOff {
                channel,
                key,
                velocity,
            } => {
                // A NoteOn of this key that still waits for its falling edge: this NoteOff
                // belongs to it, so it waits one sample longer. Delivered now, it would fall
                // before its NoteOn, and the gate would never fall again.
                let held_back_on = self
                    .deferred_mono
                    .iter()
                    .find_map(|(delay, held)| match held {
                        DeferredMonoEvent::NoteOn {
                            channel: held_channel,
                            key: held_key,
                            ..
                        } if held_key == key && (held_channel & 0x0F) == (channel & 0x0F) => {
                            Some(*delay)
                        }
                        _ => None,
                    });
                if is_mono && let Some(delay) = held_back_on {
                    self.hold_back(
                        delay + 1,
                        DeferredMonoEvent::NoteOff {
                            channel: *channel,
                            key: *key,
                            velocity: *velocity,
                        },
                    );
                    return;
                }
                if is_mono
                    && *mono_note_on_at_pos
                    && !self.sustain_down[usize::from(*channel & 0x0F)]
                {
                    // Same-sample NoteOn + NoteOff (zero-length sub-block note): hold NoteOff
                    // by 1 sample so the trigger fires for at least one sample.
                    self.hold_back(
                        1,
                        DeferredMonoEvent::NoteOff {
                            channel: *channel,
                            key: *key,
                            velocity: *velocity,
                        },
                    );
                    return;
                }
                if is_mono {
                    *mono_note_off_at_pos = true;
                }
                self.deliver_note_off(*channel, *key, *velocity);
            }
            MidiEventData::ControlChange { channel, cc, value } => {
                let ch = channel & 0x0F;
                if *cc == 64 {
                    let down = *value >= 0.5;
                    let was_down = self.sustain_down[usize::from(ch)];
                    self.sustain_down[usize::from(ch)] = down;
                    if was_down && !down {
                        self.release_sustained_voices(ch);
                    }
                }
                self.apply_cc_bindings(*cc, *value);
                if let Some((st, d1, d2)) = event.to_raw_short() {
                    if *cc == 74 {
                        self.dispatch_channel_expression(ch, st, d1, d2);
                    } else {
                        for v in &mut self.voices {
                            v.dsp.push_midi_short(0, st, d1, d2);
                        }
                    }
                }
            }
            MidiEventData::MpeSlide { channel, value } => {
                self.apply_cc_bindings(74, *value);
                if let Some((st, d1, d2)) = event.to_raw_short() {
                    self.dispatch_channel_expression(*channel, st, d1, d2);
                }
            }
            MidiEventData::PitchBend { channel, .. }
            | MidiEventData::ChannelAftertouch { channel, .. } => {
                if let Some((st, d1, d2)) = event.to_raw_short() {
                    self.dispatch_channel_expression(*channel, st, d1, d2);
                }
            }
            MidiEventData::PolyAftertouch { channel, key, .. } => {
                if let Some((st, d1, d2)) = event.to_raw_short() {
                    if !self.poly || self.voices.len() <= 1 {
                        if let Some(v) = self.voices.first_mut() {
                            v.dsp.push_midi_short(0, st, d1, d2);
                        }
                    } else {
                        for v in &mut self.voices {
                            if v.key == i32::from(*key) && v.channel == (*channel & 0x0F) {
                                v.dsp.push_midi_short(0, st, d1, d2);
                            }
                        }
                    }
                }
            }
            MidiEventData::ProgramChange { .. } | MidiEventData::RawShort { .. } => {
                if let Some((st, d1, d2)) = event.to_raw_short() {
                    for v in &mut self.voices {
                        v.dsp.push_midi_short(0, st, d1, d2);
                    }
                }
            }
            MidiEventData::SysEx(bytes) => {
                for v in &mut self.voices {
                    v.dsp.push_midi_sysex(0, bytes);
                }
            }
        }
    }

    fn apply_param_change(&mut self, change: ParamChange) {
        let idx = change.param_index;
        let Some(&current) = self.values.get(idx) else {
            return;
        };
        if change.ramp_samples == 0 {
            self.apply_param_internal(idx, change.value, true);
        } else if let Some(ramp) = self.ramps.get_mut(idx) {
            *ramp = ActiveRamp::new(current, change.value, change.ramp_samples, change.curve);
        }
    }

    /// Adds a change to the changes of the chunk.
    ///
    /// The list has a fixed room. When it is full, the changes that it holds apply at
    /// once, in their order, and the list is empty again. So a chunk with more changes
    /// than the room loses the sample of its first changes. It loses no change and no
    /// order, and it allocates nothing.
    fn gather_param_change(&mut self, change: ParamChange) {
        if self.chunk_param_changes.len() >= self.param_change_room {
            self.sort_gathered_param_changes();
            for index in 0..self.chunk_param_changes.len() {
                let (_, held) = self.chunk_param_changes[index];
                self.apply_param_change(held);
            }
            self.chunk_param_changes.clear();
        }
        let place = self.chunk_param_changes.len() as u32;
        self.chunk_param_changes.push((place, change));
    }

    /// Puts the changes of the chunk into the order of their samples, in place. The
    /// place is part of the key, so the changes of one sample keep their order.
    fn sort_gathered_param_changes(&mut self) {
        self.chunk_param_changes
            .sort_unstable_by_key(|&(place, change)| (change.sample_offset, place));
    }

    fn has_active_ramp(&self) -> bool {
        self.ramps.iter().any(|r| r.active)
    }

    fn apply_transport_at(&mut self, transport: TransportInfo, sample_offset: usize) {
        let sr = if self.sample_rate > 0.0 {
            self.sample_rate
        } else {
            48_000.0
        };
        let dt = sample_offset as f64 / sr;
        let playing = (transport.play_state & 1) != 0;
        let play_pos = if playing {
            transport.play_position + dt
        } else {
            transport.play_position
        };
        let beat_pos = if playing && transport.tempo > 0.0 {
            transport.beat_position + dt * (transport.tempo / 60.0)
        } else {
            transport.beat_position
        };
        for v in &mut self.voices {
            v.dsp.set_transport(
                transport.tempo,
                transport.play_state,
                play_pos,
                beat_pos,
                transport.ts_num,
                transport.ts_denom,
            );
        }
    }

    fn run_span_internal(
        &mut self,
        pos: usize,
        end: usize,
        global_offset: usize,
        transport: TransportInfo,
        midi_out: &mut MidiOutList,
    ) {
        let span_len = end - pos;
        if span_len == 0 || self.voices.is_empty() {
            return;
        }
        let n_in = self.ins.len();
        let n_out = self.outs.len();
        self.apply_transport_at(transport, global_offset + pos);

        let ramping = self.has_active_ramp();

        if !ramping && self.voices.len() == 1 {
            // Fast path: dispatch single-voice non-ramping spans directly through `process_block`
            // using fixed stack slice views (zero audio-thread allocation) so chunked `-vec` and
            // SoA lane loops run natively. `process_block` invokes `begin_block(span_len)` once.
            let mut in_slices: [&[f64]; MAX_CHANNELS] = [&[]; MAX_CHANNELS];
            for (dst, src) in in_slices.iter_mut().take(n_in).zip(self.ins.iter()) {
                *dst = &src[pos..end];
            }
            let mut out_slices: [&mut [f64]; MAX_CHANNELS] = std::array::from_fn(|_| &mut [][..]);
            for (dst, ch) in out_slices.iter_mut().take(n_out).zip(self.outs.iter_mut()) {
                *dst = &mut ch[pos..end];
            }
            self.voices[0].dsp.process_block(
                &in_slices[..n_in],
                &mut out_slices[..n_out],
                span_len,
            );
        } else {
            for v in &mut self.voices {
                v.dsp.begin_block(span_len);
            }

            let mut in_frame = [0.0_f64; MAX_CHANNELS];
            let mut out_frame = [0.0_f64; MAX_CHANNELS];
            let mut voice_frame = [0.0_f64; MAX_CHANNELS];

            if !ramping {
                for s in pos..end {
                    for (dst, src) in in_frame.iter_mut().take(n_in).zip(self.ins.iter()) {
                        *dst = src[s];
                    }
                    out_frame[..n_out].fill(0.0);
                    for v in &mut self.voices {
                        voice_frame[..n_out].fill(0.0);
                        v.dsp
                            .process_sample(&in_frame[..n_in], &mut voice_frame[..n_out]);
                        for (acc, &val) in out_frame[..n_out].iter_mut().zip(&voice_frame[..n_out])
                        {
                            *acc += val;
                        }
                    }
                    for (dst, &val) in self.outs.iter_mut().zip(out_frame.iter().take(n_out)) {
                        dst[s] = val;
                    }
                }
            } else {
                for s in pos..end {
                    for idx in 0..self.ramps.len() {
                        if self.ramps[idx].active {
                            let next_val = self.ramps[idx].step();
                            self.values[idx] = next_val;
                            for v in &mut self.voices {
                                v.dsp.set_param(idx, next_val);
                                v.dsp.apply_sliders();
                            }
                        }
                    }
                    for (dst, src) in in_frame.iter_mut().take(n_in).zip(self.ins.iter()) {
                        *dst = src[s];
                    }
                    if self.voices.len() == 1 {
                        self.voices[0]
                            .dsp
                            .process_sample(&in_frame[..n_in], &mut out_frame[..n_out]);
                        for (dst, &val) in self.outs.iter_mut().zip(out_frame.iter().take(n_out)) {
                            dst[s] = val;
                        }
                    } else {
                        out_frame[..n_out].fill(0.0);
                        for v in &mut self.voices {
                            voice_frame[..n_out].fill(0.0);
                            v.dsp
                                .process_sample(&in_frame[..n_in], &mut voice_frame[..n_out]);
                            for (acc, &val) in
                                out_frame[..n_out].iter_mut().zip(&voice_frame[..n_out])
                            {
                                *acc += val;
                            }
                        }
                        for (dst, &val) in self.outs.iter_mut().zip(out_frame.iter().take(n_out)) {
                            dst[s] = val;
                        }
                    }
                }
                for (idx, &val) in self.values.iter().enumerate() {
                    self.link.set_param_from_host(idx, val);
                }
            }
        }

        let base_off = (global_offset + pos) as u32;
        for v in &mut self.voices {
            v.dsp.drain_midi_out(&mut |rel_off, bytes| {
                midi_out.push(base_off.saturating_add(rel_off), bytes);
            });
            midi_out.add_dropped(v.dsp.take_midi_dropped());
        }
    }

    fn process_chunk(
        &mut self,
        chunk_start: usize,
        chunk_len: usize,
        transport: TransportInfo,
        midi: MidiOrder<'_>,
        param_changes: &[ParamChange],
        midi_out: &mut MidiOutList,
    ) {
        self.pending_armed = false;

        let mut chunk_midi = ChunkMidi::new(midi, chunk_start, chunk_len);

        // Gather parameter changes in `[chunk_start, chunk_start + chunk_len)`.
        self.chunk_param_changes.clear();
        for &ch in param_changes {
            let off = ch.sample_offset as usize;
            if off >= chunk_start && off < chunk_start + chunk_len {
                let mut local = ch;
                local.sample_offset = (off - chunk_start) as u32;
                self.gather_param_change(local);
            }
        }
        if chunk_start == 0 && !self.scheduled_params.is_empty() {
            let mut write_idx = 0usize;
            for read_idx in 0..self.scheduled_params.len() {
                let ch = self.scheduled_params[read_idx];
                let off = ch.sample_offset as usize;
                if off < chunk_len {
                    self.gather_param_change(ch);
                } else {
                    let mut later = ch;
                    later.sample_offset = (off - chunk_len) as u32;
                    self.scheduled_params[write_idx] = later;
                    write_idx += 1;
                }
            }
            self.scheduled_params.truncate(write_idx);
        }
        self.sort_gathered_param_changes();

        let mut param_cursor = 0usize;
        let mut pos = 0usize;

        while pos < chunk_len {
            let mut mono_note_on_at_pos = false;
            let mut mono_note_off_at_pos = false;

            // 1. Fire any deferred mono events ready at `pos`.
            let mut i = 0;
            while i < self.deferred_mono.len() {
                if self.deferred_mono[i].0 == 0 {
                    let (_, ev) = self.deferred_mono.remove(i);
                    match ev {
                        DeferredMonoEvent::NoteOn {
                            channel,
                            key,
                            velocity,
                        } => {
                            mono_note_on_at_pos = true;
                            self.deliver_note_on(channel, key, velocity);
                        }
                        DeferredMonoEvent::NoteOff {
                            channel,
                            key,
                            velocity,
                        } => {
                            mono_note_off_at_pos = true;
                            self.deliver_note_off(channel, key, velocity);
                        }
                    }
                } else {
                    i += 1;
                }
            }

            // 2. Apply incoming MIDI events at `pos`.
            while let Some(event) = chunk_midi.next_at(pos) {
                self.apply_midi_event(event, &mut mono_note_on_at_pos, &mut mono_note_off_at_pos);
            }

            // 3. Apply parameter changes scheduled at `pos`.
            while param_cursor < self.chunk_param_changes.len() {
                let (_, ch) = self.chunk_param_changes[param_cursor];
                if (ch.sample_offset as usize) > pos {
                    break;
                }
                self.apply_param_change(ch);
                param_cursor += 1;
            }

            // 4. Find next split point in `(pos + 1)..=chunk_len`.
            let mut next_pos = chunk_len;
            if let Some(rel_off) = chunk_midi.next_offset_after(pos) {
                next_pos = next_pos.min(rel_off);
            }
            if param_cursor < self.chunk_param_changes.len() {
                let rel_off = self.chunk_param_changes[param_cursor].1.sample_offset as usize;
                if rel_off > pos {
                    next_pos = next_pos.min(rel_off);
                }
            }
            for &(delay, _) in &self.deferred_mono {
                if delay > 0 {
                    next_pos = next_pos.min(pos + delay);
                }
            }
            let next_pos = next_pos.max(pos + 1).min(chunk_len);

            // 5. Run audio for `[pos, next_pos)`.
            self.run_span_internal(pos, next_pos, chunk_start, transport, midi_out);

            // 6. Advance deferred mono countdowns by the samples processed.
            let advanced = next_pos - pos;
            for (delay, _) in &mut self.deferred_mono {
                *delay = delay.saturating_sub(advanced);
            }
            pos = next_pos;
        }

        midi_out.add_dropped(std::mem::take(&mut self.midi_dropped));
    }

    /// Processes a multi-bus block with sample-accurate MIDI, transport, and parameter automation.
    ///
    /// The section "The MIDI of a block" of the [module documentation](self) holds the
    /// rules of the MIDI that the device gets and sends, and of the allocations.
    pub fn process_buses(&mut self, ctx: &mut ProcessContext<'_>) {
        let total_frames = ctx.frames;
        if total_frames == 0 || self.max_block == 0 {
            return;
        }
        if self.auto_sync_panel_params {
            self.sync_panel_params_to_dsp();
        }
        self.sync_panel_meters_to_dsp();

        let n_in = self.ins.len();
        let n_out = self.outs.len();
        let (midi_places, unordered) = self.order_midi(ctx.midi_in);
        let midi = MidiOrder {
            events: ctx.midi_in,
            places: unordered.then_some(&midi_places[..]),
        };
        let mut offset = 0usize;
        while offset < total_frames {
            let chunk_len = (total_frames - offset).min(self.max_block);

            // Flatten input buses (main + sidechain/auxiliary) into `self.ins`.
            let mut flat_ch = 0usize;
            for bus in ctx.input_buses {
                for ch_slice in *bus {
                    if flat_ch >= n_in {
                        break;
                    }
                    let dst = &mut self.ins[flat_ch][..chunk_len];
                    if ch_slice.len() >= offset + chunk_len {
                        dst.copy_from_slice(&ch_slice[offset..offset + chunk_len]);
                    } else if offset < ch_slice.len() {
                        let avail = ch_slice.len() - offset;
                        dst[..avail].copy_from_slice(&ch_slice[offset..]);
                        dst[avail..].fill(0.0);
                    } else {
                        dst.fill(0.0);
                    }
                    flat_ch += 1;
                }
            }
            while flat_ch < n_in {
                self.ins[flat_ch][..chunk_len].fill(0.0);
                flat_ch += 1;
            }

            self.process_chunk(
                offset,
                chunk_len,
                ctx.transport,
                midi,
                ctx.param_changes,
                ctx.midi_out,
            );

            // Unflatten `self.outs` back into `ctx.output_buses`.
            let mut flat_out = 0usize;
            for bus in ctx.output_buses.iter_mut() {
                for ch_slice in bus.iter_mut() {
                    let avail = ch_slice.len().saturating_sub(offset).min(chunk_len);
                    if flat_out < n_out {
                        ch_slice[offset..offset + avail]
                            .copy_from_slice(&self.outs[flat_out][..avail]);
                    } else {
                        ch_slice[offset..offset + avail].fill(0.0);
                    }
                    flat_out += 1;
                }
            }

            offset += chunk_len;
        }
        self.midi_places = midi_places;

        self.update_live_latency_and_tail();
        self.publish_telemetry();
    }

    /// Processes `frames` samples from the internal scratch buffers (convenience for flat wrappers).
    ///
    /// [`Engine::last_midi_out`] holds the MIDI that the device sent in the run, and
    /// [`Engine::last_midi_dropped`] holds the count of the messages that the run dropped.
    pub fn run(&mut self, frames: usize) {
        let frames = frames.min(self.max_block);
        if frames == 0 {
            return;
        }
        if self.auto_sync_panel_params {
            self.sync_panel_params_to_dsp();
        }
        self.sync_panel_meters_to_dsp();

        let mut midi_in = std::mem::take(&mut self.queued_midi);
        let mut midi_out = std::mem::replace(&mut self.last_midi_out, MidiOutList::growing(0));
        midi_out.clear();
        let transport = self.transport;
        let (midi_places, unordered) = self.order_midi(&midi_in);
        let midi = MidiOrder {
            events: &midi_in,
            places: unordered.then_some(&midi_places[..]),
        };
        self.process_chunk(0, frames, transport, midi, &[], &mut midi_out);
        self.midi_places = midi_places;
        midi_in.clear();
        self.queued_midi = midi_in;
        self.last_midi_out = midi_out;
        self.update_live_latency_and_tail();
    }

    /// Reads aggregated meter probe `index` across all active voices (max by absolute magnitude).
    pub fn read_meter(&self, index: usize) -> Option<f64> {
        if index >= S::METERS.len() || self.voices.is_empty() {
            return None;
        }
        let mut best = self.voices[0].dsp.read_meter(index);
        for v in &self.voices[1..] {
            let val = v.dsp.read_meter(index);
            if val.abs() > best.abs() {
                best = val;
            }
        }
        Some(best)
    }

    /// Writes a meter probe value into every voice and mirrors it into [`PanelLink`].
    pub fn write_meter(&mut self, index: usize, value: f64) {
        for v in &mut self.voices {
            v.dsp.write_meter(index, value);
        }
        self.link.set_meter_from_dsp(index, value);
    }

    /// Returns the aggregated display buffer `index` (updated by [`Self::publish_telemetry`]).
    pub fn display_buffer(&self, index: usize) -> &[f64] {
        if self.voices.len() == 1 {
            return self.voices[0].dsp.display_buffer(index);
        }
        self.display_scratch
            .get(index)
            .map(Vec::as_slice)
            .unwrap_or(&[])
    }

    /// Aggregates meter probes and display buffers across all voices and publishes to [`PanelLink`].
    pub fn publish_telemetry(&mut self) {
        if self.voices.is_empty() {
            return;
        }
        for i in 0..S::METERS.len() {
            if let Some(value) = self.read_meter(i) {
                self.link.set_meter_from_dsp(i, value);
            }
        }
        let display_count = self.link.display_count();
        if self.voices.len() == 1 {
            for i in 0..display_count {
                let buf = self.voices[0].dsp.display_buffer(i);
                self.link.publish_display(i, buf);
            }
        } else {
            for i in 0..display_count {
                if let Some(scratch) = self.display_scratch.get_mut(i) {
                    scratch.fill(0.0);
                    for v in &self.voices {
                        let buf = v.dsp.display_buffer(i);
                        for (dst, &src) in scratch.iter_mut().zip(buf.iter()) {
                            *dst += src;
                        }
                    }
                    self.link.publish_display(i, scratch);
                }
            }
        }
    }

    /// Serializes the JSFX `serialize` state of the first voice into little-endian bytes.
    pub fn save_custom_state(&mut self) -> Vec<u8> {
        let floats = match self.voices.first_mut() {
            Some(v) if S::HAS_SERIALIZE => v.dsp.serialize_save(),
            _ => self.pending_state.clone().unwrap_or_default(),
        };
        let mut out = Vec::with_capacity(floats.len() * 8);
        for f in floats {
            out.extend_from_slice(&f.to_le_bytes());
        }
        out
    }

    /// Restores `serialize` state now and again after subsequent resets until the next audio run.
    pub fn load_custom_state(&mut self, data: &[u8]) {
        if !S::HAS_SERIALIZE {
            return;
        }
        let mut floats = Vec::with_capacity(data.len() / 8);
        for chunk in data.chunks_exact(8) {
            let arr: [u8; 8] = chunk.try_into().unwrap();
            floats.push(f64::from_le_bytes(arr));
        }
        for v in &mut self.voices {
            v.dsp.serialize_load(&floats);
        }
        self.pending_state = Some(floats);
        self.pending_armed = true;
    }
}

/// Encodes bytes as lowercase hex for text-based state stores.
pub fn hex_encode(data: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(data.len() * 2);
    for b in data {
        out.push(HEX[(b >> 4) as usize] as char);
        out.push(HEX[(b & 15) as usize] as char);
    }
    out
}

/// Decodes [`hex_encode`] output.
pub fn hex_decode(text: &str) -> Option<Vec<u8>> {
    let digit = |c: u8| match c {
        b'0'..=b'9' => Some(c - b'0'),
        b'a'..=b'f' => Some(c - b'a' + 10),
        b'A'..=b'F' => Some(c - b'A' + 10),
        _ => None,
    };
    let bytes = text.as_bytes();
    if !bytes.len().is_multiple_of(2) {
        return None;
    }
    bytes
        .chunks_exact(2)
        .map(|p| Some(digit(p[0])? << 4 | digit(p[1])?))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::spec::AudioResourceData;
    use crate::testing::{MidiEchoSpec, MonoSpec, PolySpec, SidechainSpec, StatefulSpec};

    #[test]
    fn hex_round_trips() {
        let data = [0u8, 1, 0xab, 0xff, 0x10];
        assert_eq!(hex_decode(&hex_encode(&data)).unwrap(), data);
        assert!(hex_decode("abc").is_none());
        assert!(hex_decode("zz").is_none());
    }

    fn prepared<S: EffectSpec>(max_block: usize) -> Engine<S> {
        let mut engine = Engine::new(new_link::<S>());
        engine.prepare(48_000.0, max_block);
        engine
    }

    #[test]
    fn sample_accurate_param_ramps_and_midi_offsets() {
        let mut engine = prepared::<MonoSpec>(16);
        engine.set_param(0, 1.0); // amount = 1.0
        let in_buf = [1.0_f64; 8];
        let mut out_buf = [0.0_f64; 8];
        let in_bus: [&[f64]; 1] = [&in_buf];
        let in_buses: [&[&[f64]]; 1] = [&in_bus];
        let mut out_bus: [&mut [f64]; 1] = [&mut out_buf];
        let mut out_buses: [&mut [&mut [f64]]; 1] = [&mut out_bus];
        let mut midi_out = MidiOutList::growing(0);

        // Linear ramp on param 0 from 1.0 to 5.0 over 4 samples starting at offset 2,
        // plus a NoteOn at offset 6 with velocity 127/127 = 1.0.
        let changes = [ParamChange::linear(2, 0, 5.0, 4)];
        let midi_in = [MidiEvent {
            sample_offset: 6,
            data: MidiEventData::NoteOn {
                channel: 0,
                key: 69,
                velocity: 1.0,
            },
        }];

        let mut ctx = ProcessContext {
            input_buses: &in_buses,
            output_buses: &mut out_buses,
            frames: 8,
            transport: TransportInfo::default(),
            midi_in: &midi_in,
            midi_out: &mut midi_out,
            param_changes: &changes,
        };
        engine.process_buses(&mut ctx);

        // Samples 0..2: amount = 1.0, gate = 0 -> 1.0
        assert!((out_buf[0] - 1.0).abs() < 1e-9);
        assert!((out_buf[1] - 1.0).abs() < 1e-9);
        // Samples 2..6: linear ramp 1 -> 2, 3, 4, 5
        assert!((out_buf[2] - 2.0).abs() < 1e-9);
        assert!((out_buf[3] - 3.0).abs() < 1e-9);
        assert!((out_buf[4] - 4.0).abs() < 1e-9);
        assert!((out_buf[5] - 5.0).abs() < 1e-9);
        // Samples 6..8: amount = 5.0 + gate(1.0)*gain(1.0) = 6.0
        assert!((out_buf[6] - 6.0).abs() < 1e-9);
        assert!((out_buf[7] - 6.0).abs() < 1e-9);
    }

    #[test]
    fn exponential_param_ramp_moves_monotonically_to_target() {
        let mut engine = prepared::<MonoSpec>(16);
        engine.set_param(0, 1.0);
        let in_buf = [1.0_f64; 4];
        let mut out_buf = [0.0_f64; 4];
        let in_bus: [&[f64]; 1] = [&in_buf];
        let in_buses: [&[&[f64]]; 1] = [&in_bus];
        let mut out_bus: [&mut [f64]; 1] = [&mut out_buf];
        let mut out_buses: [&mut [&mut [f64]]; 1] = [&mut out_bus];
        let mut midi_out = MidiOutList::growing(0);

        let changes = [ParamChange::exponential(0, 0, 16.0, 4)];
        let mut ctx = ProcessContext {
            input_buses: &in_buses,
            output_buses: &mut out_buses,
            frames: 4,
            transport: TransportInfo::default(),
            midi_in: &[],
            midi_out: &mut midi_out,
            param_changes: &changes,
        };
        engine.process_buses(&mut ctx);

        // 1 * 16^(1/4)=2, 16^(2/4)=4, 16^(3/4)=8, 16^(4/4)=16
        assert!((out_buf[0] - 2.0).abs() < 1e-9);
        assert!((out_buf[1] - 4.0).abs() < 1e-9);
        assert!((out_buf[2] - 8.0).abs() < 1e-9);
        assert!((out_buf[3] - 16.0).abs() < 1e-9);
    }

    #[test]
    fn multi_bus_sidechain_routes_aux_channels_to_dsp() {
        let mut engine = prepared::<SidechainSpec>(8);
        let main_l = [1.0_f64; 4];
        let main_r = [2.0_f64; 4];
        let sc_l = [0.5_f64; 4];
        let sc_r = [0.25_f64; 4];
        let mut out_l = [0.0_f64; 4];
        let mut out_r = [0.0_f64; 4];

        let main_in: [&[f64]; 2] = [&main_l, &main_r];
        let sc_in: [&[f64]; 2] = [&sc_l, &sc_r];
        let in_buses: [&[&[f64]]; 2] = [&main_in, &sc_in];
        let mut main_out: [&mut [f64]; 2] = [&mut out_l, &mut out_r];
        let mut out_buses: [&mut [&mut [f64]]; 1] = [&mut main_out];
        let mut midi_out = MidiOutList::growing(0);

        let mut ctx = ProcessContext {
            input_buses: &in_buses,
            output_buses: &mut out_buses,
            frames: 4,
            transport: TransportInfo::default(),
            midi_in: &[],
            midi_out: &mut midi_out,
            param_changes: &[],
        };
        engine.process_buses(&mut ctx);

        // SidechainDsp computes out_l = main_l * sc_l, out_r = main_r * sc_r.
        assert_eq!(out_l, [0.5; 4]);
        assert_eq!(out_r, [0.5; 4]);
    }

    #[test]
    fn runtime_polyphony_distinct_voice_seeds_and_multi_voice_telemetry() {
        let mut engine = prepared::<PolySpec>(8);
        assert_eq!(engine.max_voices(), 4);
        engine.set_max_voices(6);
        assert_eq!(engine.max_voices(), 6);

        // Trigger notes on voices 0 and 1. Voice 0 plays soft, voice 1 plays loud.
        let in_buf = [0.0_f64; 4];
        let mut out_buf = [0.0_f64; 4];
        let in_bus: [&[f64]; 1] = [&in_buf];
        let in_buses: [&[&[f64]]; 1] = [&in_bus];
        let mut out_bus: [&mut [f64]; 1] = [&mut out_buf];
        let mut out_buses: [&mut [&mut [f64]]; 1] = [&mut out_bus];
        let mut midi_out = MidiOutList::growing(0);

        let midi_in = [
            MidiEvent {
                sample_offset: 0,
                data: MidiEventData::NoteOn {
                    channel: 0,
                    key: 60,
                    velocity: 0.2,
                },
            },
            MidiEvent {
                sample_offset: 0,
                data: MidiEventData::NoteOn {
                    channel: 0,
                    key: 64,
                    velocity: 0.9,
                },
            },
        ];
        let mut ctx = ProcessContext {
            input_buses: &in_buses,
            output_buses: &mut out_buses,
            frames: 4,
            transport: TransportInfo::default(),
            midi_in: &midi_in,
            midi_out: &mut midi_out,
            param_changes: &[],
        };
        engine.process_buses(&mut ctx);

        // Voice 0 meter ~0.2, Voice 1 meter ~0.9: aggregated meter MUST pick up voice 1 (~0.9)!
        let meter = engine.link().meter(0).unwrap();
        assert!(
            meter > 0.85,
            "expected aggregated poly meter > 0.85, got {meter}"
        );

        // Distinct per-voice seeds: display[4] records voice_seed in FakeNativeDsp; summed across
        // 6 voices (0 + 1 + 2 + 3 + 4 + 5 = 15) proves every voice got its own seed!
        let mut disp = [0.0_f64; 5];
        engine.link().read_display(0, &mut disp);
        assert_eq!(disp[4], 15.0);
    }

    #[test]
    fn a_mono_note_off_stays_behind_the_note_on_that_was_held_back() {
        let mut engine = prepared::<MonoSpec>(16);
        engine.set_param(0, 0.0); // amount = 0 so output = gate * gain directly.
        let in_buf = [0.0_f64; 6];
        let mut out_buf = [0.0_f64; 6];
        let in_bus: [&[f64]; 1] = [&in_buf];
        let in_buses: [&[&[f64]]; 1] = [&in_bus];
        let mut out_bus: [&mut [f64]; 1] = [&mut out_buf];
        let mut out_buses: [&mut [&mut [f64]]; 1] = [&mut out_bus];
        let mut midi_out = MidiOutList::growing(0);
        let note = |sample_offset, key, on| MidiEvent {
            sample_offset,
            data: if on {
                MidiEventData::NoteOn {
                    channel: 0,
                    key,
                    velocity: 1.0,
                }
            } else {
                MidiEventData::NoteOff {
                    channel: 0,
                    key,
                    velocity: 0.0,
                }
            },
        };

        // Offset 0: NoteOn(60). Offset 2: NoteOff(60), then NoteOn(62) and NoteOff(62), all on
        // one sample. The NoteOn waits one sample for the falling edge, so its own NoteOff
        // must wait one sample more. Otherwise the gate never falls again.
        let midi_in = [
            note(0, 60, true),
            note(2, 60, false),
            note(2, 62, true),
            note(2, 62, false),
        ];

        let mut ctx = ProcessContext {
            input_buses: &in_buses,
            output_buses: &mut out_buses,
            frames: 6,
            transport: TransportInfo::default(),
            midi_in: &midi_in,
            midi_out: &mut midi_out,
            param_changes: &[],
        };
        engine.process_buses(&mut ctx);

        assert!(
            out_buf[0] > 0.5 && out_buf[1] > 0.5,
            "NoteOn(60) holds the gate"
        );
        assert_eq!(out_buf[2], 0.0, "NoteOff(60) drops the gate at sample 2");
        assert!(
            out_buf[3] > 0.5,
            "the held-back NoteOn(62) triggers at sample 3"
        );
        assert_eq!(
            out_buf[4], 0.0,
            "NoteOff(62) follows its NoteOn at sample 4"
        );
        assert_eq!(out_buf[5], 0.0);
    }

    #[test]
    fn clean_mono_retriggers_and_same_sample_sub_block_notes() {
        let mut engine = prepared::<MonoSpec>(16);
        engine.set_param(0, 0.0); // amount = 0 so output = gate * gain directly.
        let in_buf = [0.0_f64; 6];
        let mut out_buf = [0.0_f64; 6];
        let in_bus: [&[f64]; 1] = [&in_buf];
        let in_buses: [&[&[f64]]; 1] = [&in_bus];
        let mut out_bus: [&mut [f64]; 1] = [&mut out_buf];
        let mut out_buses: [&mut [&mut [f64]]; 1] = [&mut out_bus];
        let mut midi_out = MidiOutList::growing(0);

        // Offset 0: NoteOn(60) + NoteOff(60) on the SAME sample (sub-block note).
        // Must stay high at sample 0, drop at sample 1!
        // Offset 3: NoteOn(62). Offset 4: NoteOff(62) + NoteOn(64) on the SAME sample.
        // Must drop at sample 4 and retrigger high at sample 5!
        let midi_in = [
            MidiEvent {
                sample_offset: 0,
                data: MidiEventData::NoteOn {
                    channel: 0,
                    key: 60,
                    velocity: 1.0,
                },
            },
            MidiEvent {
                sample_offset: 0,
                data: MidiEventData::NoteOff {
                    channel: 0,
                    key: 60,
                    velocity: 0.0,
                },
            },
            MidiEvent {
                sample_offset: 3,
                data: MidiEventData::NoteOn {
                    channel: 0,
                    key: 62,
                    velocity: 1.0,
                },
            },
            MidiEvent {
                sample_offset: 4,
                data: MidiEventData::NoteOff {
                    channel: 0,
                    key: 62,
                    velocity: 0.0,
                },
            },
            MidiEvent {
                sample_offset: 4,
                data: MidiEventData::NoteOn {
                    channel: 0,
                    key: 64,
                    velocity: 1.0,
                },
            },
        ];

        let mut ctx = ProcessContext {
            input_buses: &in_buses,
            output_buses: &mut out_buses,
            frames: 6,
            transport: TransportInfo::default(),
            midi_in: &midi_in,
            midi_out: &mut midi_out,
            param_changes: &[],
        };
        engine.process_buses(&mut ctx);

        assert!(
            out_buf[0] > 0.5,
            "same-sample NoteOn+NoteOff must trigger sample 0"
        );
        assert_eq!(out_buf[1], 0.0, "deferred NoteOff must clear sample 1");
        assert_eq!(out_buf[2], 0.0);
        assert!(out_buf[3] > 0.5, "NoteOn(62) active at sample 3");
        assert_eq!(
            out_buf[4], 0.0,
            "same-sample NoteOff+NoteOn must give clean low pulse at sample 4"
        );
        assert!(
            out_buf[5] > 0.5,
            "deferred NoteOn(64) must rise cleanly at sample 5"
        );
    }

    #[test]
    fn sustain_pedal_mpe_sysex_and_sample_accurate_midi_out() {
        let mut engine = prepared::<PolySpec>(16);
        engine.set_param(0, 0.0);
        let in_buf = [0.0_f64; 6];
        let mut out_buf = [0.0_f64; 6];
        let in_bus: [&[f64]; 1] = [&in_buf];
        let in_buses: [&[&[f64]]; 1] = [&in_bus];
        let mut out_bus: [&mut [f64]; 1] = [&mut out_buf];
        let mut out_buses: [&mut [&mut [f64]]; 1] = [&mut out_bus];
        let mut midi_out = MidiOutList::growing(0);

        // Hold sustain (CC 64 = 1.0) at 0, NoteOn at 0, NoteOff at 2 (held by sustain!),
        // release sustain at 4 -> note finally turns off at 4!
        let midi_in = [
            MidiEvent {
                sample_offset: 0,
                data: MidiEventData::ControlChange {
                    channel: 1,
                    cc: 64,
                    value: 1.0,
                },
            },
            MidiEvent {
                sample_offset: 0,
                data: MidiEventData::NoteOn {
                    channel: 1,
                    key: 60,
                    velocity: 1.0,
                },
            },
            MidiEvent {
                sample_offset: 1,
                data: MidiEventData::PitchBend {
                    channel: 1,
                    value: 0.5,
                },
            },
            MidiEvent {
                sample_offset: 1,
                data: MidiEventData::ChannelAftertouch {
                    channel: 1,
                    pressure: 0.75,
                },
            },
            MidiEvent {
                sample_offset: 2,
                data: MidiEventData::NoteOff {
                    channel: 1,
                    key: 60,
                    velocity: 0.0,
                },
            },
            MidiEvent {
                sample_offset: 4,
                data: MidiEventData::ControlChange {
                    channel: 1,
                    cc: 64,
                    value: 0.0,
                },
            },
        ];

        let mut ctx = ProcessContext {
            input_buses: &in_buses,
            output_buses: &mut out_buses,
            frames: 6,
            transport: TransportInfo::default(),
            midi_in: &midi_in,
            midi_out: &mut midi_out,
            param_changes: &[],
        };
        engine.process_buses(&mut ctx);

        assert!(out_buf[0] > 0.5);
        assert!(
            out_buf[2] > 0.5,
            "sustain pedal must hold note through offset 2"
        );
        assert!(out_buf[3] > 0.5);
        assert_eq!(
            out_buf[4], 0.0,
            "releasing sustain pedal must turn note off at offset 4"
        );

        // MIDI echo effect checks SysEx + sample-accurate MIDI output draining.
        let mut echo = prepared::<MidiEchoSpec>(8);
        let sysex = vec![0xF0, 0x7D, 0x01, 0x02, 0xF7];
        let midi_events = [
            MidiEvent {
                sample_offset: 3,
                data: MidiEventData::NoteOn {
                    channel: 0,
                    key: 64,
                    velocity: 1.0,
                },
            },
            MidiEvent {
                sample_offset: 5,
                data: MidiEventData::SysEx(sysex.clone()),
            },
        ];
        let mut echoed = MidiOutList::growing(0);
        let mut empty_out: [&mut [&mut [f64]]; 0] = [];
        let mut ctx2 = ProcessContext {
            input_buses: &[],
            output_buses: &mut empty_out,
            frames: 8,
            transport: TransportInfo::default(),
            midi_in: &midi_events,
            midi_out: &mut echoed,
            param_changes: &[],
        };
        echo.process_buses(&mut ctx2);
        assert_eq!(echoed.len(), 2);
        assert_eq!(echoed[0].sample_offset, 3);
        assert_eq!(echoed[0].bytes, vec![0x90, 64, 127]);
        assert_eq!(echoed[1].sample_offset, 5);
        assert_eq!(echoed[1].bytes, sysex);
    }

    #[test]
    fn live_latency_tail_and_bidirectional_meter_sync() {
        let mut engine = prepared::<MonoSpec>(8);
        // Param 1 (`mix`) drives FakeNativeDsp dynamic pdc_delay = (mix * 100.0) and tail = (mix * 1000.0).
        engine.set_param(1, 0.64);
        engine.run(2);
        assert_eq!(engine.latency_samples(), 64);
        assert_eq!(engine.tail_samples(), 640);
        assert_eq!(engine.link().latency_samples(), 64);
        assert_eq!(engine.link().tail_samples(), 640);

        // Panel resets meter 0 to -12.0; before next block runs, engine syncs it back into DSP.
        engine.link().set_meter_from_panel(0, -12.0);
        engine.sync_panel_meters_to_dsp();
        assert_eq!(engine.read_meter(0), Some(-12.0));
    }

    #[test]
    fn loaded_serialize_state_survives_resets_until_next_run() {
        let mut engine = prepared::<StatefulSpec>(8);
        let saved = 42.0_f64.to_le_bytes().to_vec();
        engine.load_custom_state(&saved);
        assert_eq!(engine.save_custom_state(), saved);

        engine.reset();
        assert_eq!(engine.save_custom_state(), saved);
        engine.run(3);
        assert_eq!(engine.save_custom_state(), 45.0_f64.to_le_bytes().to_vec());
        engine.reset();
        assert_eq!(engine.save_custom_state(), 0.0_f64.to_le_bytes().to_vec());
    }

    #[test]
    fn resource_provider_and_gmem_bridge_into_native_dsp() {
        use crate::spec::{BusLayoutSpec, NativeDsp, ParamSpec, PluginFeature};
        use std::sync::atomic::Ordering;

        #[derive(Default)]
        struct ResourceInspectDsp {
            bytes_loaded: Vec<(String, Vec<u8>)>,
            audio_loaded: Vec<(String, usize, f64, Vec<f64>)>,
            gmem: Option<Arc<Vec<AtomicU64>>>,
        }

        impl NativeDsp for ResourceInspectDsp {
            const NUM_INPUTS: usize = 1;
            const NUM_OUTPUTS: usize = 1;
            const NUM_PARAMS: usize = 0;
            const NUM_METERS: usize = 0;
            const NUM_DISPLAY_BUFFERS: usize = 0;
            const IS_INSTRUMENT: bool = false;

            fn new() -> Self {
                Self::default()
            }
            fn set_voice_seed(&mut self, _: u32) {}
            fn init(&mut self, _: f64) {}
            fn reset(&mut self) {}
            fn set_param(&mut self, _: usize, _: f64) {}
            fn get_param(&self, _: usize) -> f64 {
                0.0
            }
            fn apply_sliders(&mut self) {}
            fn set_transport(&mut self, _: f64, _: i32, _: f64, _: f64, _: i32, _: i32) {}
            fn push_midi_short(&mut self, _: u32, _: u8, _: u8, _: u8) {}
            fn push_midi_sysex(&mut self, _: u32, _: &[u8]) {}
            fn drain_midi_out(&mut self, _: &mut dyn FnMut(u32, &[u8])) {}
            fn load_resource_bytes(&mut self, name: &str, data: &[u8]) {
                self.bytes_loaded.push((name.to_string(), data.to_vec()));
            }
            fn load_audio_resource(
                &mut self,
                name: &str,
                channels: usize,
                sample_rate: f64,
                interleaved: &[f64],
            ) {
                self.audio_loaded.push((
                    name.to_string(),
                    channels,
                    sample_rate,
                    interleaved.to_vec(),
                ));
            }
            fn set_gmem(&mut self, gmem: Option<Arc<Vec<AtomicU64>>>) {
                self.gmem = gmem;
            }
            fn begin_block(&mut self, _: usize) {}
            fn process_sample(&mut self, _: &[f64], outputs: &mut [f64]) {
                if let Some(slot) = outputs.first_mut() {
                    let bytes_sum: f64 = self
                        .bytes_loaded
                        .iter()
                        .flat_map(|(_, b)| b.iter())
                        .map(|&v| f64::from(v))
                        .sum();
                    let audio_sum: f64 = self
                        .audio_loaded
                        .iter()
                        .flat_map(|(_, _, _, s)| s.iter())
                        .sum();
                    let gmem_val = self
                        .gmem
                        .as_ref()
                        .map_or(0.0, |g| f64::from_bits(g[3].load(Ordering::Relaxed)));
                    *slot = bytes_sum + audio_sum + gmem_val;
                }
            }
            fn process_block(
                &mut self,
                inputs: &[&[f64]],
                outputs: &mut [&mut [f64]],
                num_frames: usize,
            ) {
                let mut out = [0.0; 1];
                for i in 0..num_frames {
                    let inp = [inputs
                        .first()
                        .and_then(|c| c.get(i))
                        .copied()
                        .unwrap_or(0.0)];
                    self.process_sample(&inp, &mut out);
                    if let Some(ch) = outputs.first_mut() {
                        ch[i] = out[0];
                    }
                }
            }
            fn read_meter(&self, _: usize) -> f64 {
                0.0
            }
            fn write_meter(&mut self, _: usize, _: f64) {}
            fn display_buffer(&self, _: usize) -> &[f64] {
                &[]
            }
            fn pdc_delay(&self) -> f64 {
                0.0
            }
            fn ext_tail_size(&self) -> f64 {
                0.0
            }
            fn serialize_save(&mut self) -> Vec<f64> {
                Vec::new()
            }
            fn serialize_load(&mut self, _: &[f64]) {}
        }

        struct ResourceInspectSpec;
        impl EffectSpec for ResourceInspectSpec {
            type Dsp = ResourceInspectDsp;
            const NAME: &'static str = "ResourceInspect";
            const VENDOR: &'static str = "gedk";
            const VERSION: &'static str = "0.1.0";
            const DESCRIPTION: &'static str = "Resource and gmem inspection fixture";
            const CLAP_ID: &'static str = "test.resource.inspect";
            const LV2_URI: &'static str = "urn:test:resource-inspect";
            const VST3_CLASS_ID: [u8; 16] = *b"ResInspectVst301";
            const FEATURES: &'static [PluginFeature] = &[PluginFeature::AudioEffect];
            const BUS_LAYOUTS: &'static [BusLayoutSpec] = &[BusLayoutSpec::mono()];
            const PARAMS: &'static [ParamSpec] = &[];
            const RESOURCES: &'static [&'static str] = &["table.bin", "kick.wav"];
        }

        struct MemProvider;
        impl ResourceProvider for MemProvider {
            fn load_bytes(&mut self, name: &str) -> Option<Vec<u8>> {
                (name == "table.bin").then(|| vec![1, 2, 3, 4])
            }
            fn load_audio(&mut self, name: &str) -> Option<AudioResourceData> {
                (name == "kick.wav").then(|| AudioResourceData {
                    channels: 1,
                    sample_rate: 48_000.0,
                    interleaved: vec![0.25, 0.5, 0.75],
                })
            }
        }

        let mut engine = prepared::<ResourceInspectSpec>(8);
        let mut provider = MemProvider;
        engine.load_resources(&mut provider);
        let gmem: Arc<Vec<AtomicU64>> = Arc::new((0..16).map(|_| AtomicU64::new(0)).collect());
        gmem[3].store(100.0_f64.to_bits(), Ordering::Relaxed);
        engine.set_gmem(Some(gmem.clone()));

        assert_eq!(engine.voices.len(), 1);
        assert_eq!(
            engine.voices[0].dsp.bytes_loaded,
            vec![("table.bin".to_string(), vec![1, 2, 3, 4])]
        );
        assert_eq!(
            engine.voices[0].dsp.audio_loaded,
            vec![("kick.wav".to_string(), 1, 48_000.0, vec![0.25, 0.5, 0.75])]
        );
        let voice0_gmem = engine.voices[0]
            .dsp
            .gmem
            .as_ref()
            .expect("original voice must receive gmem");
        assert!(Arc::ptr_eq(voice0_gmem, &gmem));

        // Growing voice count delivers cached resources and the same gmem backing to the added voice.
        engine.set_max_voices(2);
        assert_eq!(engine.max_voices(), 2);
        assert_eq!(engine.voices.len(), 2);

        for (idx, voice) in engine.voices.iter().enumerate() {
            assert_eq!(
                voice.dsp.bytes_loaded,
                vec![("table.bin".to_string(), vec![1, 2, 3, 4])],
                "voice {idx} missing resource bytes"
            );
            assert_eq!(
                voice.dsp.audio_loaded,
                vec![("kick.wav".to_string(), 1, 48_000.0, vec![0.25, 0.5, 0.75])],
                "voice {idx} missing audio resource"
            );
            let vg = voice
                .dsp
                .gmem
                .as_ref()
                .expect("voice must share gmem backing");
            assert!(
                Arc::ptr_eq(vg, &gmem),
                "voice {idx} does not share the same gmem Arc"
            );
        }

        // Mutating shared memory through voice 0 is immediately visible to voice 1.
        engine.voices[0].dsp.gmem.as_ref().unwrap()[3]
            .store(250.0_f64.to_bits(), Ordering::Relaxed);
        let seen_by_voice1 =
            f64::from_bits(engine.voices[1].dsp.gmem.as_ref().unwrap()[3].load(Ordering::Relaxed));
        assert_eq!(seen_by_voice1, 250.0);

        // Both voices observe the payloads and mutated gmem value during processing.
        let mut out0 = [0.0];
        let mut out1 = [0.0];
        engine.voices[0].dsp.process_sample(&[0.0], &mut out0);
        engine.voices[1].dsp.process_sample(&[0.0], &mut out1);
        // bytes (1+2+3+4=10) + audio (0.25+0.5+0.75=1.5) + gmem (250) = 261.5
        assert_eq!(out0[0], 261.5);
        assert_eq!(out1[0], 261.5);
    }

    #[test]
    fn active_ramp_recursive_matches_closed_form() {
        let n = 256u32;

        let mut lin = ActiveRamp::new(-2.0, 6.0, n, RampCurve::Linear);
        for i in 1..n {
            let expected = -2.0 + 8.0 * (f64::from(i) / f64::from(n));
            assert!((lin.step() - expected).abs() < 1e-12);
            assert!(lin.active);
        }
        assert_eq!(lin.step(), 6.0);
        assert!(!lin.active);

        let mut exp_pos = ActiveRamp::new(0.25, 4.0, n, RampCurve::Exponential);
        for i in 1..n {
            let expected = 0.25 * (4.0_f64 / 0.25).powf(f64::from(i) / f64::from(n));
            assert!((exp_pos.step() - expected).abs() < 1e-11);
            assert!(exp_pos.active);
        }
        assert_eq!(exp_pos.step(), 4.0);
        assert!(!exp_pos.active);

        let mut exp_zero = ActiveRamp::new(-1.0, 3.0, n, RampCurve::Exponential);
        const K: f64 = 5.0;
        let denom = 1.0 - (-K).exp();
        for i in 1..n {
            let t = f64::from(i) / f64::from(n);
            let expected = -1.0 + 4.0 * ((1.0 - (-K * t).exp()) / denom);
            assert!((exp_zero.step() - expected).abs() < 1e-12);
            assert!(exp_zero.active);
        }
        assert_eq!(exp_zero.step(), 3.0);
        assert!(!exp_zero.active);
    }
}
