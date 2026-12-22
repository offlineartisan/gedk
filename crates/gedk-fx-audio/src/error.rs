use std::fmt;

/// Structured errors returned by the audio/MIDI I/O and real-time processing layer.
#[derive(Debug)]
pub enum AudioError {
    /// WAV file could not be read or decoded.
    InvalidWav(String),
    /// Hardware audio device setup failed.
    AudioDevice(String),
    /// Hardware MIDI device setup failed.
    MidiDevice(String),
    /// Lock-free command queue was full.
    QueueFull,
    /// Audio processor reported an error during block rendering.
    ProcessFailed(String),
    /// Running audio stream reported an error, such as a device that went away.
    StreamFailed(String),
}

impl fmt::Display for AudioError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            AudioError::InvalidWav(msg) => write!(f, "invalid WAV audio: {msg}"),
            AudioError::AudioDevice(msg) => write!(f, "audio device error: {msg}"),
            AudioError::MidiDevice(msg) => write!(f, "MIDI device error: {msg}"),
            AudioError::QueueFull => write!(f, "audio command queue is full"),
            AudioError::ProcessFailed(msg) => write!(f, "audio processing failed: {msg}"),
            AudioError::StreamFailed(msg) => write!(f, "audio stream failed: {msg}"),
        }
    }
}

impl std::error::Error for AudioError {}
