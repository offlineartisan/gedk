use serde::{Deserialize, Serialize};

/// Host-side stereo input and output peak and RMS telemetry for one audio block.
#[derive(Debug, Clone, Copy, Default, PartialEq, Serialize, Deserialize)]
pub struct IoMetrics {
    pub input_peak: [f32; 2],
    pub input_rms: [f32; 2],
    pub output_peak: [f32; 2],
    pub output_rms: [f32; 2],
    pub frames_processed: u64,
}

/// Raw 3-byte MIDI message stamped with a block-relative sample offset.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct RawMidiMessage {
    pub data: [u8; 3],
    pub sample_offset: u32,
}

/// Parsed channel-voice MIDI 1.0 message decoded from raw bytes.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub enum ParsedMidiMessage {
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
    PolyAftertouch {
        channel: u8,
        key: u8,
        pressure: f32,
        sample_offset: u32,
    },
    ControlChange {
        channel: u8,
        cc: u8,
        value: f32,
        sample_offset: u32,
    },
    ProgramChange {
        channel: u8,
        program: u8,
        sample_offset: u32,
    },
    ChannelAftertouch {
        channel: u8,
        pressure: f32,
        sample_offset: u32,
    },
    PitchBend {
        channel: u8,
        /// Signed pitch bend in `[-1.0, 1.0]`.
        value: f32,
        sample_offset: u32,
    },
    Raw {
        data: [u8; 3],
        sample_offset: u32,
    },
}

/// Conversion from incoming 3-byte hardware MIDI messages into a processor's event type.
pub trait FromRawMidi {
    fn from_raw_midi(data: [u8; 3], sample_offset: u32) -> Self;
}

impl FromRawMidi for RawMidiMessage {
    fn from_raw_midi(data: [u8; 3], sample_offset: u32) -> Self {
        Self {
            data,
            sample_offset,
        }
    }
}

impl FromRawMidi for ParsedMidiMessage {
    fn from_raw_midi(data: [u8; 3], sample_offset: u32) -> Self {
        parse_midi_message(&data, sample_offset).unwrap_or(ParsedMidiMessage::Raw {
            data,
            sample_offset,
        })
    }
}

/// Decodes a 1..=3 byte MIDI 1.0 message into a structured [`ParsedMidiMessage`].
pub fn parse_midi_message(bytes: &[u8], sample_offset: u32) -> Option<ParsedMidiMessage> {
    if bytes.is_empty() || bytes.len() > 3 {
        return None;
    }
    let status = bytes[0];
    let kind = status & 0xF0;
    let channel = status & 0x0F;
    let d1 = bytes.get(1).copied().unwrap_or(0) & 0x7F;
    let d2 = bytes.get(2).copied().unwrap_or(0) & 0x7F;

    match kind {
        0x80 if bytes.len() == 3 => Some(ParsedMidiMessage::NoteOff {
            channel,
            key: d1,
            velocity: f32::from(d2) / 127.0,
            sample_offset,
        }),
        0x90 if bytes.len() == 3 => {
            if d2 == 0 {
                Some(ParsedMidiMessage::NoteOff {
                    channel,
                    key: d1,
                    velocity: 0.0,
                    sample_offset,
                })
            } else {
                Some(ParsedMidiMessage::NoteOn {
                    channel,
                    key: d1,
                    velocity: f32::from(d2) / 127.0,
                    sample_offset,
                })
            }
        }
        0xA0 if bytes.len() == 3 => Some(ParsedMidiMessage::PolyAftertouch {
            channel,
            key: d1,
            pressure: f32::from(d2) / 127.0,
            sample_offset,
        }),
        0xB0 if bytes.len() == 3 => Some(ParsedMidiMessage::ControlChange {
            channel,
            cc: d1,
            value: f32::from(d2) / 127.0,
            sample_offset,
        }),
        0xC0 if bytes.len() >= 2 => Some(ParsedMidiMessage::ProgramChange {
            channel,
            program: d1,
            sample_offset,
        }),
        0xD0 if bytes.len() >= 2 => Some(ParsedMidiMessage::ChannelAftertouch {
            channel,
            pressure: f32::from(d1) / 127.0,
            sample_offset,
        }),
        0xE0 if bytes.len() == 3 => {
            let raw = u16::from(d1) | (u16::from(d2) << 7);
            let centered = (f32::from(raw) - 8192.0) / 8192.0;
            Some(ParsedMidiMessage::PitchBend {
                channel,
                value: centered.clamp(-1.0, 1.0),
                sample_offset,
            })
        }
        _ => {
            let mut data = [0u8; 3];
            data[..bytes.len()].copy_from_slice(bytes);
            Some(ParsedMidiMessage::Raw {
                data,
                sample_offset,
            })
        }
    }
}
