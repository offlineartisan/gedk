use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use cpal::{BufferSize, Device, Sample, SampleFormat, SampleRate, Stream, StreamConfig};
use midir::{Ignore, MidiInput, MidiInputConnection};
use rtrb::{Consumer, Producer, RingBuffer};
use serde::{Deserialize, Serialize};

use crate::engine::{AudioControl, AudioProcessor, AudioProcessorCore};
use crate::error::AudioError;
use crate::types::FromRawMidi;

const MIDI_QUEUE_CAP: usize = 512;
const LIVE_INPUT_RING_MULT: usize = 16;
/// Blocks of live input that may wait in the ring after an output callback took its frames.
const LIVE_INPUT_MAX_WAIT_BLOCKS: usize = 2;

/// Thread-safe callback invoked from the `midir` input thread on hardware MIDI CC (`0xB0..=0xBF`).
pub type MidiCcCallback = Arc<dyn Fn(u8, f64) + Send + Sync>;

/// Thread-safe callback invoked when a running audio stream reports an error.
///
/// It receives [`AudioError::StreamFailed`]. It runs on a thread of the audio backend, so it
/// must return quickly.
pub type StreamErrorCallback = Arc<dyn Fn(AudioError) + Send + Sync>;

/// Host callbacks of a real-time session.
#[derive(Clone, Default)]
pub struct AudioCallbacks {
    /// Receives each hardware MIDI CC message of the MIDI input of the session.
    pub on_midi_cc: Option<MidiCcCallback>,
    /// Receives each error that the output stream or the input stream reports after it starts.
    pub on_stream_error: Option<StreamErrorCallback>,
}

/// Summary of an audio input or output device exposed by `cpal`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AudioDeviceInfo {
    pub name: String,
    pub host: String,
    pub is_default: bool,
    pub default_sample_rate: u32,
    pub max_channels: u16,
}

/// Available audio input and output devices on this machine.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct AudioDeviceList {
    pub inputs: Vec<AudioDeviceInfo>,
    pub outputs: Vec<AudioDeviceInfo>,
}

/// Summary of a hardware MIDI input port exposed by `midir`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MidiDeviceInfo {
    pub index: usize,
    pub name: String,
}

/// Configuration for opening a real-time `cpal` audio and `midir` MIDI session.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AudioStreamConfig {
    pub output_device: Option<String>,
    pub input_device: Option<String>,
    pub midi_input: Option<String>,
    pub sample_rate: Option<u32>,
    pub block_size: usize,
}

impl Default for AudioStreamConfig {
    fn default() -> Self {
        Self {
            output_device: None,
            input_device: None,
            midi_input: None,
            sample_rate: None,
            block_size: 512,
        }
    }
}

/// Lists all available audio input and output devices without failing on headless hosts.
pub fn list_audio_devices() -> AudioDeviceList {
    let host = cpal::default_host();
    let host_name = host.id().name().to_string();
    let default_out = host.default_output_device().and_then(|d| d.name().ok());
    let default_in = host.default_input_device().and_then(|d| d.name().ok());

    let mut outputs = Vec::new();
    if let Ok(devs) = host.output_devices() {
        for dev in devs {
            if let Ok(name) = dev.name() {
                let (sr, ch) = dev
                    .default_output_config()
                    .map(|c| (c.sample_rate().0, c.channels()))
                    .unwrap_or((48_000, 2));
                outputs.push(AudioDeviceInfo {
                    is_default: default_out.as_deref() == Some(name.as_str()),
                    name,
                    host: host_name.clone(),
                    default_sample_rate: sr,
                    max_channels: ch,
                });
            }
        }
    }

    let mut inputs = Vec::new();
    if let Ok(devs) = host.input_devices() {
        for dev in devs {
            if let Ok(name) = dev.name() {
                let (sr, ch) = dev
                    .default_input_config()
                    .map(|c| (c.sample_rate().0, c.channels()))
                    .unwrap_or((48_000, 2));
                inputs.push(AudioDeviceInfo {
                    is_default: default_in.as_deref() == Some(name.as_str()),
                    name,
                    host: host_name.clone(),
                    default_sample_rate: sr,
                    max_channels: ch,
                });
            }
        }
    }

    AudioDeviceList { inputs, outputs }
}

/// Lists all available hardware MIDI input ports without failing when MIDI is unavailable.
pub fn list_midi_inputs() -> Vec<MidiDeviceInfo> {
    let Ok(midi) = MidiInput::new("gedk-fx-audio-enum") else {
        return Vec::new();
    };
    midi.ports()
        .iter()
        .enumerate()
        .filter_map(|(index, port)| {
            midi.port_name(port)
                .ok()
                .map(|name| MidiDeviceInfo { index, name })
        })
        .collect()
}

/// Active hardware audio and MIDI stream handles plus negotiated stream parameters.
///
/// Hosts that layer extra ownership on top of [`AudioControl`] should store this struct
/// ahead of their control handle so audio and MIDI callbacks stop before resources drop.
pub struct AudioStreams {
    _output_stream: Stream,
    _input_stream: Option<Stream>,
    _midi_connection: Option<MidiInputConnection<()>>,
    sample_rate: f64,
    block_size: usize,
    output_channels: u16,
    output_buffer_frames: Option<usize>,
    input_callbacks: Arc<AtomicU64>,
    output_device_name: String,
    input_device_name: Option<String>,
    midi_input_name: Option<String>,
}

impl AudioStreams {
    pub fn sample_rate(&self) -> f64 {
        self.sample_rate
    }

    pub fn block_size(&self) -> usize {
        self.block_size
    }

    /// Returns the channel count of the output stream.
    pub fn output_channels(&self) -> u16 {
        self.output_channels
    }

    /// Returns the buffer size that the output device runs at, in frames.
    ///
    /// `None` means that the device could not take the block size of the session, so it runs
    /// at a buffer size of its own.
    pub fn output_buffer_frames(&self) -> Option<usize> {
        self.output_buffer_frames
    }

    /// Returns how many callbacks the input stream ran so far.
    ///
    /// A count that stays at zero tells a host that the input device gives no audio at all.
    pub fn input_callbacks(&self) -> u64 {
        self.input_callbacks.load(Ordering::Relaxed)
    }

    pub fn output_device_name(&self) -> &str {
        &self.output_device_name
    }

    pub fn input_device_name(&self) -> Option<&str> {
        self.input_device_name.as_deref()
    }

    pub fn midi_input_name(&self) -> Option<&str> {
        self.midi_input_name.as_deref()
    }
}

/// Live `cpal` + `midir` real-time audio and MIDI engine.
///
/// The struct keeps `streams` ahead of `control` so audio and MIDI callbacks stop before
/// `AudioControl` drops active or retired processor resources and paired owners.
pub struct RealtimeAudioEngine<P: AudioProcessor, O = ()> {
    streams: AudioStreams,
    control: AudioControl<P, O>,
}

impl<P: AudioProcessor, O> RealtimeAudioEngine<P, O>
where
    P::Event: FromRawMidi,
{
    /// Opens the requested audio and MIDI streams and starts real-time playback.
    pub fn start(config: AudioStreamConfig) -> Result<Self, AudioError> {
        Self::start_with_midi_cc_callback(config, None)
    }

    /// Opens the requested audio and MIDI streams, forwarding incoming hardware MIDI CC
    /// messages to `on_midi_cc` in addition to the audio-thread MIDI ring buffer.
    pub fn start_with_midi_cc_callback(
        config: AudioStreamConfig,
        on_midi_cc: Option<MidiCcCallback>,
    ) -> Result<Self, AudioError> {
        Self::start_with_callbacks(
            config,
            AudioCallbacks {
                on_midi_cc,
                on_stream_error: None,
            },
        )
    }

    /// Opens the requested audio and MIDI streams with the callbacks of the host.
    ///
    /// `callbacks.on_stream_error` receives each error that a stream reports after it starts,
    /// such as a device that went away.
    pub fn start_with_callbacks(
        config: AudioStreamConfig,
        callbacks: AudioCallbacks,
    ) -> Result<Self, AudioError> {
        let AudioCallbacks {
            on_midi_cc,
            on_stream_error,
        } = callbacks;
        let host = cpal::default_host();
        let output_device = find_output_device(&host, config.output_device.as_deref())?;
        let output_device_name = output_device
            .name()
            .unwrap_or_else(|_| "Default Output".to_string());

        let default_out_cfg = output_device.default_output_config().map_err(|e| {
            AudioError::AudioDevice(format!("failed to query default output config: {e}"))
        })?;
        let out_channels = default_out_cfg.channels().max(1);
        let sample_rate = config
            .sample_rate
            .unwrap_or_else(|| default_out_cfg.sample_rate().0)
            .max(8_000);
        let block_size = config.block_size.clamp(32, 4096);

        let (midi_tx, midi_rx) = RingBuffer::new(MIDI_QUEUE_CAP);
        let (midi_connection, midi_input_name) = match config.midi_input.as_deref() {
            Some(wanted) => {
                let (conn, name) = open_midi_input(wanted, midi_tx, on_midi_cc)?;
                (Some(conn), Some(name))
            }
            None => (None, None),
        };

        let (live_tx, live_rx) = RingBuffer::new(block_size * 2 * LIVE_INPUT_RING_MULT);
        let input_callbacks = Arc::new(AtomicU64::new(0));
        let (input_stream, input_device_name) = match config.input_device.as_deref() {
            Some(wanted) => {
                let dev = find_input_device(&host, Some(wanted))?;
                let name = dev.name().unwrap_or_else(|_| wanted.to_string());
                let stream = build_input_stream(
                    &dev,
                    sample_rate,
                    block_size,
                    live_tx,
                    input_callbacks.clone(),
                    on_stream_error.clone(),
                )?;
                stream.play().map_err(|e| {
                    AudioError::AudioDevice(format!("failed to start audio input stream: {e}"))
                })?;
                (Some(stream), Some(name))
            }
            None => (None, None),
        };

        let (control, core) = AudioProcessorCore::<P>::pair_with_owner(
            f64::from(sample_rate),
            block_size,
            Some(midi_rx),
        );

        let (output_stream, output_buffer_frames) = build_output_stream(
            &output_device,
            &default_out_cfg,
            sample_rate,
            block_size,
            core,
            live_rx,
            on_stream_error,
        )?;
        output_stream.play().map_err(|e| {
            AudioError::AudioDevice(format!("failed to start audio output stream: {e}"))
        })?;

        Ok(Self {
            streams: AudioStreams {
                _output_stream: output_stream,
                _input_stream: input_stream,
                _midi_connection: midi_connection,
                sample_rate: f64::from(sample_rate),
                block_size,
                output_channels: out_channels,
                output_buffer_frames,
                input_callbacks,
                output_device_name,
                input_device_name,
                midi_input_name,
            },
            control,
        })
    }
}

impl<P: AudioProcessor, O> RealtimeAudioEngine<P, O> {
    /// Splits this engine into its active hardware streams and control handle.
    pub fn into_parts(self) -> (AudioStreams, AudioControl<P, O>) {
        (self.streams, self.control)
    }

    pub fn control(&self) -> &AudioControl<P, O> {
        &self.control
    }

    pub fn control_mut(&mut self) -> &mut AudioControl<P, O> {
        &mut self.control
    }

    pub fn sample_rate(&self) -> f64 {
        self.streams.sample_rate()
    }

    pub fn block_size(&self) -> usize {
        self.streams.block_size()
    }

    pub fn output_device_name(&self) -> &str {
        self.streams.output_device_name()
    }

    pub fn input_device_name(&self) -> Option<&str> {
        self.streams.input_device_name()
    }

    pub fn midi_input_name(&self) -> Option<&str> {
        self.streams.midi_input_name()
    }
}

fn find_output_device(host: &cpal::Host, wanted: Option<&str>) -> Result<Device, AudioError> {
    if let Some(name) = wanted {
        let devs = host
            .output_devices()
            .map_err(|e| AudioError::AudioDevice(format!("failed to list output devices: {e}")))?;
        for dev in devs {
            if dev.name().ok().as_deref() == Some(name) {
                return Ok(dev);
            }
        }
        return Err(AudioError::AudioDevice(format!(
            "audio output device not found: {name}"
        )));
    }
    host.default_output_device()
        .ok_or_else(|| AudioError::AudioDevice("no default audio output device available".into()))
}

fn find_input_device(host: &cpal::Host, wanted: Option<&str>) -> Result<Device, AudioError> {
    if let Some(name) = wanted {
        let devs = host
            .input_devices()
            .map_err(|e| AudioError::AudioDevice(format!("failed to list input devices: {e}")))?;
        for dev in devs {
            if dev.name().ok().as_deref() == Some(name) {
                return Ok(dev);
            }
        }
        return Err(AudioError::AudioDevice(format!(
            "audio input device not found: {name}"
        )));
    }
    host.default_input_device()
        .ok_or_else(|| AudioError::AudioDevice("no default audio input device available".into()))
}

/// Forwards one incoming hardware MIDI message to the audio-thread ring buffer and
/// notifies `on_midi_cc` when the message is a 3-byte Control Change (`0xB0..=0xBF`).
pub fn handle_hardware_midi_message<E: FromRawMidi>(
    message: &[u8],
    midi_tx: &mut Producer<E>,
    on_midi_cc: Option<&MidiCcCallback>,
) {
    if !message.is_empty() && message.len() <= 3 {
        let mut data = [0u8; 3];
        data[..message.len()].copy_from_slice(message);
        let _ = midi_tx.push(E::from_raw_midi(data, 0));
        if message.len() == 3
            && (data[0] & 0xF0) == 0xB0
            && let Some(cb) = on_midi_cc
        {
            let cc = data[1] & 0x7F;
            let norm_val = f64::from(data[2] & 0x7F) / 127.0;
            cb(cc, norm_val);
        }
    }
}

fn open_midi_input<E: FromRawMidi + Send + 'static>(
    wanted: &str,
    mut midi_tx: Producer<E>,
    on_midi_cc: Option<MidiCcCallback>,
) -> Result<(MidiInputConnection<()>, String), AudioError> {
    let midi_in = MidiInput::new("gedk-fx-audio")
        .map_err(|e| AudioError::MidiDevice(format!("failed to initialize MIDI input: {e}")))?;
    let ports = midi_in.ports();
    let matched = ports
        .iter()
        .find(|p| midi_in.port_name(p).ok().as_deref() == Some(wanted));
    let Some(port) = matched else {
        return Err(AudioError::MidiDevice(format!(
            "MIDI input port not found: {wanted}"
        )));
    };
    let name = midi_in
        .port_name(port)
        .unwrap_or_else(|_| wanted.to_string());
    let conn = midi_in
        .connect(
            port,
            "gedk-fx-audio-in",
            move |_stamp, message, _| {
                handle_hardware_midi_message(message, &mut midi_tx, on_midi_cc.as_ref());
            },
            (),
        )
        .map_err(|e| AudioError::MidiDevice(format!("failed to connect MIDI port {name}: {e}")))?;
    Ok((conn, name))
}

/// Open hardware MIDI input port that needs no audio stream.
///
/// A host opens one value for each port. So several ports can run at once, and a port can open
/// or close while audio plays. Dropping the value closes the port.
pub struct MidiInputPort {
    _connection: MidiInputConnection<()>,
    name: String,
}

impl MidiInputPort {
    /// Opens the input port with the exact name `port_name`.
    ///
    /// `client_name` is the name that the system shows for this MIDI client. `on_message`
    /// receives the bytes of each message on the MIDI thread. It receives no system exclusive
    /// message, no timing clock and no active sensing.
    pub fn open(
        client_name: &str,
        port_name: &str,
        mut on_message: impl FnMut(&[u8]) + Send + 'static,
    ) -> Result<Self, AudioError> {
        let mut midi_in = MidiInput::new(client_name)
            .map_err(|e| AudioError::MidiDevice(format!("failed to initialize MIDI input: {e}")))?;
        midi_in.ignore(Ignore::All);
        let ports = midi_in.ports();
        let matched = ports
            .iter()
            .find(|p| midi_in.port_name(p).ok().as_deref() == Some(port_name));
        let Some(port) = matched else {
            return Err(AudioError::MidiDevice(format!(
                "MIDI input port not found: {port_name}"
            )));
        };
        let connection = midi_in
            .connect(
                port,
                &format!("{client_name} input"),
                move |_stamp, message, _| on_message(message),
                (),
            )
            .map_err(|e| {
                AudioError::MidiDevice(format!("failed to connect MIDI port {port_name}: {e}"))
            })?;
        Ok(Self {
            _connection: connection,
            name: port_name.to_string(),
        })
    }

    /// Returns the name of the port.
    pub fn name(&self) -> &str {
        &self.name
    }
}

/// Drops the live input frames that waited too long, and returns how many frames it dropped.
///
/// `live_rx` holds stereo frames as pairs of samples. After the call it holds at most
/// `wanted_frames + max_waiting_frames` frames, and the newest frames stay. The function never
/// locks and never allocates.
pub fn discard_late_live_input(
    live_rx: &mut Consumer<f32>,
    wanted_frames: usize,
    max_waiting_frames: usize,
) -> usize {
    let most = wanted_frames
        .saturating_add(max_waiting_frames)
        .saturating_mul(2);
    let late = live_rx.slots().saturating_sub(most) & !1;
    if late > 0
        && let Ok(chunk) = live_rx.read_chunk(late)
    {
        chunk.commit_all();
    }
    late / 2
}

fn report_stream_error(
    on_stream_error: Option<&StreamErrorCallback>,
    stream: &str,
    error: cpal::StreamError,
) {
    if let Some(callback) = on_stream_error {
        callback(AudioError::StreamFailed(format!(
            "{stream} stream: {error}"
        )));
    }
}

fn build_input_stream(
    device: &Device,
    sample_rate: u32,
    block_size: usize,
    live_tx: Producer<f32>,
    callbacks: Arc<AtomicU64>,
    on_stream_error: Option<StreamErrorCallback>,
) -> Result<Stream, AudioError> {
    let default_cfg = device
        .default_input_config()
        .map_err(|e| AudioError::AudioDevice(format!("failed to query input config: {e}")))?;
    let format = default_cfg.sample_format();
    let channels = default_cfg.channels().max(1);
    let selected = if device
        .supported_input_configs()
        .ok()
        .is_some_and(|mut cfgs| {
            cfgs.any(|c| {
                c.channels() == channels
                    && c.min_sample_rate().0 <= sample_rate
                    && c.max_sample_rate().0 >= sample_rate
                    && matches!(
                        c.buffer_size(),
                        cpal::SupportedBufferSize::Range { min, max }
                            if (*min as usize) <= block_size && block_size <= (*max as usize)
                    )
            })
        }) {
        StreamConfig {
            channels,
            sample_rate: SampleRate(sample_rate),
            buffer_size: BufferSize::Fixed(block_size as u32),
        }
    } else {
        StreamConfig {
            channels,
            sample_rate: SampleRate(sample_rate),
            buffer_size: BufferSize::Default,
        }
    };

    match format {
        SampleFormat::F32 => build_typed_input::<f32>(
            device,
            &selected,
            usize::from(channels),
            live_tx,
            callbacks,
            on_stream_error,
        ),
        SampleFormat::I16 => build_typed_input::<i16>(
            device,
            &selected,
            usize::from(channels),
            live_tx,
            callbacks,
            on_stream_error,
        ),
        SampleFormat::U16 => build_typed_input::<u16>(
            device,
            &selected,
            usize::from(channels),
            live_tx,
            callbacks,
            on_stream_error,
        ),
        other => Err(AudioError::AudioDevice(format!(
            "unsupported audio input sample format: {other:?}"
        ))),
    }
}

fn build_typed_input<T>(
    device: &Device,
    config: &StreamConfig,
    channels: usize,
    mut live_tx: Producer<f32>,
    callbacks: Arc<AtomicU64>,
    on_stream_error: Option<StreamErrorCallback>,
) -> Result<Stream, AudioError>
where
    T: cpal::SizedSample + cpal::Sample,
    f32: cpal::FromSample<T>,
{
    device
        .build_input_stream(
            config,
            move |data: &[T], _| {
                callbacks.fetch_add(1, Ordering::Relaxed);
                for frame in data.chunks_exact(channels) {
                    let l = f32::from_sample(frame[0]);
                    let r = if channels > 1 {
                        f32::from_sample(frame[1])
                    } else {
                        l
                    };
                    let _ = live_tx.push(l);
                    let _ = live_tx.push(r);
                }
            },
            move |err| report_stream_error(on_stream_error.as_ref(), "input", err),
            None,
        )
        .map_err(|e| AudioError::AudioDevice(format!("failed to open audio input stream: {e}")))
}

fn build_output_stream<P: AudioProcessor>(
    device: &Device,
    device_cfg: &cpal::SupportedStreamConfig,
    sample_rate: u32,
    block_size: usize,
    core: AudioProcessorCore<P>,
    live_rx: Consumer<f32>,
    on_stream_error: Option<StreamErrorCallback>,
) -> Result<(Stream, Option<usize>), AudioError> {
    let format = device_cfg.sample_format();
    let channels = device_cfg.channels().max(1);
    let fixed_cfg = StreamConfig {
        channels,
        sample_rate: SampleRate(sample_rate),
        buffer_size: BufferSize::Fixed(block_size as u32),
    };
    let default_cfg = StreamConfig {
        channels,
        sample_rate: SampleRate(sample_rate),
        buffer_size: BufferSize::Default,
    };

    let selected = if device
        .supported_output_configs()
        .ok()
        .is_some_and(|mut cfgs| {
            cfgs.any(|c| {
                c.channels() == channels
                    && c.min_sample_rate().0 <= sample_rate
                    && c.max_sample_rate().0 >= sample_rate
                    && matches!(
                        c.buffer_size(),
                        cpal::SupportedBufferSize::Range { min, max }
                            if (*min as usize) <= block_size && block_size <= (*max as usize)
                    )
            })
        }) {
        (fixed_cfg, Some(block_size))
    } else {
        (default_cfg, None)
    };
    let (selected, buffer_frames) = selected;

    let stream = match format {
        SampleFormat::F32 => build_typed_output::<f32, P>(
            device,
            &selected,
            block_size,
            core,
            live_rx,
            on_stream_error,
        ),
        SampleFormat::I16 => build_typed_output::<i16, P>(
            device,
            &selected,
            block_size,
            core,
            live_rx,
            on_stream_error,
        ),
        SampleFormat::U16 => build_typed_output::<u16, P>(
            device,
            &selected,
            block_size,
            core,
            live_rx,
            on_stream_error,
        ),
        other => Err(AudioError::AudioDevice(format!(
            "unsupported audio output sample format: {other:?}"
        ))),
    }?;
    Ok((stream, buffer_frames))
}

struct CallbackScratch<P: AudioProcessor> {
    core: AudioProcessorCore<P>,
    live_rx: Consumer<f32>,
    live_l: Vec<f32>,
    live_r: Vec<f32>,
    out_l: Vec<f32>,
    out_r: Vec<f32>,
}

fn build_typed_output<T, P>(
    device: &Device,
    config: &StreamConfig,
    block_size: usize,
    core: AudioProcessorCore<P>,
    live_rx: Consumer<f32>,
    on_stream_error: Option<StreamErrorCallback>,
) -> Result<Stream, AudioError>
where
    T: cpal::SizedSample + Sample + cpal::FromSample<f32>,
    P: AudioProcessor,
{
    let channels = usize::from(config.channels.max(1));
    let mut state = CallbackScratch {
        core,
        live_rx,
        live_l: vec![0.0; block_size],
        live_r: vec![0.0; block_size],
        out_l: vec![0.0; block_size],
        out_r: vec![0.0; block_size],
    };

    device
        .build_output_stream(
            config,
            move |data: &mut [T], _| {
                let total_frames = data.len() / channels;
                // The input stream has a clock of its own. Input that waited too long is late.
                discard_late_live_input(
                    &mut state.live_rx,
                    total_frames,
                    block_size * LIVE_INPUT_MAX_WAIT_BLOCKS,
                );
                let mut offset = 0;
                while offset < total_frames {
                    let n = (total_frames - offset).min(state.core.max_block_size());
                    for i in 0..n {
                        state.live_l[i] = state.live_rx.pop().unwrap_or(0.0);
                        state.live_r[i] = state.live_rx.pop().unwrap_or(0.0);
                    }
                    let _ = state.core.render_block(
                        Some((&state.live_l[..n], &state.live_r[..n])),
                        &mut state.out_l[..n],
                        &mut state.out_r[..n],
                        n,
                    );
                    write_interleaved_output(
                        &state.out_l[..n],
                        &state.out_r[..n],
                        data,
                        offset,
                        channels,
                    );
                    offset += n;
                }
            },
            move |err| report_stream_error(on_stream_error.as_ref(), "output", err),
            None,
        )
        .map_err(|e| AudioError::AudioDevice(format!("failed to open audio output stream: {e}")))
}

/// Writes rendered stereo samples into an interleaved `cpal` output buffer.
///
/// One-channel devices receive the mean of left and right so right-only signal still plays.
/// Stereo and wider devices receive left on channel 0, right on channel 1, and silence on
/// any extra channels.
fn write_interleaved_output<T>(
    out_l: &[f32],
    out_r: &[f32],
    data: &mut [T],
    frame_offset: usize,
    channels: usize,
) where
    T: Sample + cpal::FromSample<f32>,
{
    let frames = out_l.len().min(out_r.len());
    if channels == 1 {
        for i in 0..frames {
            data[frame_offset + i] = T::from_sample(0.5 * (out_l[i] + out_r[i]));
        }
        return;
    }
    for i in 0..frames {
        let base = (frame_offset + i) * channels;
        data[base] = T::from_sample(out_l[i]);
        data[base + 1] = T::from_sample(out_r[i]);
        for ch in 2..channels {
            data[base + ch] = T::from_sample(0.0f32);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mono_output_averages_left_and_right_samples() {
        let left = [0.0f32, 0.0, 0.6, -0.4];
        let right = [0.8f32, -0.5, 0.2, 0.4];
        let mut mono = vec![0.0f32; 4];

        write_interleaved_output(&left, &right, &mut mono, 0, 1);

        assert!(
            (mono[0] - 0.4).abs() < 1e-6,
            "right-only sample: {}",
            mono[0]
        );
        assert!(
            (mono[1] + 0.25).abs() < 1e-6,
            "right-only negative: {}",
            mono[1]
        );
        assert!((mono[2] - 0.4).abs() < 1e-6, "stereo average: {}", mono[2]);
        assert!(mono[3].abs() < 1e-6, "opposing average: {}", mono[3]);
    }

    #[test]
    fn stereo_and_multichannel_output_preserve_left_and_right_channels() {
        let left = [0.25f32, -0.5];
        let right = [0.75f32, 0.5];

        let mut stereo = vec![0.0f32; 4];
        write_interleaved_output(&left, &right, &mut stereo, 0, 2);
        assert_eq!(stereo, [0.25, 0.75, -0.5, 0.5]);

        let mut quad = vec![9.0f32; 8];
        write_interleaved_output(&left, &right, &mut quad, 0, 4);
        assert_eq!(quad, [0.25, 0.75, 0.0, 0.0, -0.5, 0.5, 0.0, 0.0]);
    }
}
