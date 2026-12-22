use std::fmt;
use std::path::PathBuf;

/// Structured errors returned by the plug-in host and audio engine.
#[derive(Debug)]
pub enum HostError {
    /// Bundle file or executable was not found at the given path.
    BundleNotFound(PathBuf),
    /// File extension or bundle layout is not a supported CLAP or VST3 plug-in.
    UnsupportedFormat(PathBuf),
    /// Dynamic library failed to load.
    LibraryLoad { path: PathBuf, reason: String },
    /// Expected C ABI entry symbol was missing from the loaded library.
    MissingSymbol { path: PathBuf, symbol: &'static str },
    /// Plug-in ABI version is incompatible with this host.
    IncompatibleVersion { path: PathBuf, detail: String },
    /// Plug-in factory exposed no instantiable audio plug-ins.
    NoPluginsFound(PathBuf),
    /// Plug-in initialization or instantiation failed.
    InitFailed(String),
    /// Audio activation or stream setup failed.
    ActivationFailed(String),
    /// Plug-in state save or restore failed.
    StateFailed(String),
    /// Parameter lookup, formatting, or parsing failed.
    InvalidParameter(String),
    /// Audio processing call returned an error status.
    ProcessFailed(String),
    /// WAV file could not be read or decoded.
    InvalidWav(String),
    /// Hardware audio device setup failed.
    AudioDevice(String),
    /// Hardware MIDI device setup failed.
    MidiDevice(String),
    /// Lock-free command queue was full.
    QueueFull,
}

impl fmt::Display for HostError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            HostError::BundleNotFound(path) => {
                write!(f, "plug-in bundle not found: {}", path.display())
            }
            HostError::UnsupportedFormat(path) => {
                write!(f, "unsupported plug-in format: {}", path.display())
            }
            HostError::LibraryLoad { path, reason } => {
                write!(f, "failed to load library {}: {reason}", path.display())
            }
            HostError::MissingSymbol { path, symbol } => {
                write!(f, "missing symbol `{symbol}` in {}", path.display())
            }
            HostError::IncompatibleVersion { path, detail } => {
                write!(
                    f,
                    "incompatible plug-in ABI in {}: {detail}",
                    path.display()
                )
            }
            HostError::NoPluginsFound(path) => {
                write!(f, "no audio plug-ins found in {}", path.display())
            }
            HostError::InitFailed(msg) => write!(f, "plug-in init failed: {msg}"),
            HostError::ActivationFailed(msg) => write!(f, "plug-in activation failed: {msg}"),
            HostError::StateFailed(msg) => write!(f, "plug-in state error: {msg}"),
            HostError::InvalidParameter(msg) => write!(f, "invalid parameter: {msg}"),
            HostError::ProcessFailed(msg) => write!(f, "audio processing failed: {msg}"),
            HostError::InvalidWav(msg) => write!(f, "invalid WAV audio: {msg}"),
            HostError::AudioDevice(msg) => write!(f, "audio device error: {msg}"),
            HostError::MidiDevice(msg) => write!(f, "MIDI device error: {msg}"),
            HostError::QueueFull => write!(f, "audio command queue is full"),
        }
    }
}

impl std::error::Error for HostError {}

impl From<gedk_fx_audio::AudioError> for HostError {
    fn from(err: gedk_fx_audio::AudioError) -> Self {
        match err {
            gedk_fx_audio::AudioError::InvalidWav(msg) => HostError::InvalidWav(msg),
            gedk_fx_audio::AudioError::AudioDevice(msg) => HostError::AudioDevice(msg),
            gedk_fx_audio::AudioError::MidiDevice(msg) => HostError::MidiDevice(msg),
            gedk_fx_audio::AudioError::QueueFull => HostError::QueueFull,
            gedk_fx_audio::AudioError::ProcessFailed(msg) => HostError::ProcessFailed(msg),
            gedk_fx_audio::AudioError::StreamFailed(msg) => HostError::AudioDevice(msg),
        }
    }
}
