//! nih-plug wrapper: CLAP, VST3, and Standalone from one format-agnostic [`EffectSpec`].
//!
//! Translates runtime-owned [`BusLayoutSpec`], [`MidiIoConfig`], and [`PluginFeature`]
//! descriptors into `nih_plug` types strictly within this feature-gated module.

use std::any::Any;
use std::cell::RefCell;
use std::num::NonZeroU32;
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::ThreadId;

use nih_plug::prelude::*;

use crate::engine::{Engine, MidiEvent, MidiEventData, MidiOutEvent, TransportInfo, new_link};
use crate::link::{GestureEvent, GestureKind, PanelLink};
use crate::params::{GedkParams, HostResizeTarget};
use crate::spec::{
    BusLayoutSpec, EffectSpec, MIN_EDITOR_SIZE, MidiIoConfig, PluginFeature, clamp_editor_size,
    pack_editor_size, unpack_editor_size,
};
use crate::{PanelBackend, RawParentWindow};

thread_local! {
    static CAPTURED_RESIZE_TARGET: RefCell<Option<Arc<dyn HostResizeTarget>>> =
        const { RefCell::new(None) };
}

pub(crate) fn clear_captured_resize_target() {
    CAPTURED_RESIZE_TARGET.with(|slot| {
        *slot.borrow_mut() = None;
    });
}

pub(crate) fn take_captured_resize_target() -> Option<Arc<dyn HostResizeTarget>> {
    CAPTURED_RESIZE_TARGET.with(|slot| slot.borrow_mut().take())
}

const MAX_LAYOUTS: usize = 8;
const MAX_AUX_BUSES: usize = 4;
const MAX_FEATURES: usize = 16;

const fn to_nih_midi(cfg: MidiIoConfig) -> MidiConfig {
    match cfg {
        MidiIoConfig::None => MidiConfig::None,
        MidiIoConfig::Basic => MidiConfig::Basic,
        MidiIoConfig::Full => MidiConfig::MidiCCs,
    }
}

const fn to_clap_feature(f: PluginFeature) -> ClapFeature {
    match f {
        PluginFeature::Instrument => ClapFeature::Instrument,
        PluginFeature::AudioEffect => ClapFeature::AudioEffect,
        PluginFeature::NoteEffect => ClapFeature::NoteEffect,
        PluginFeature::Analyzer => ClapFeature::Analyzer,
        PluginFeature::Synthesizer => ClapFeature::Synthesizer,
        PluginFeature::Sampler => ClapFeature::Sampler,
        PluginFeature::Drum => ClapFeature::Drum,
        PluginFeature::DrumMachine => ClapFeature::DrumMachine,
        PluginFeature::Filter => ClapFeature::Filter,
        PluginFeature::Phaser => ClapFeature::Phaser,
        PluginFeature::Equalizer => ClapFeature::Equalizer,
        PluginFeature::Deesser => ClapFeature::Deesser,
        PluginFeature::PhaseVocoder => ClapFeature::PhaseVocoder,
        PluginFeature::Granular => ClapFeature::Granular,
        PluginFeature::FrequencyShifter => ClapFeature::FrequencyShifter,
        PluginFeature::PitchShifter => ClapFeature::PitchShifter,
        PluginFeature::Distortion => ClapFeature::Distortion,
        PluginFeature::TransientShaper => ClapFeature::TransientShaper,
        PluginFeature::Compressor => ClapFeature::Compressor,
        PluginFeature::Expander => ClapFeature::Expander,
        PluginFeature::Gate => ClapFeature::Gate,
        PluginFeature::Limiter => ClapFeature::Limiter,
        PluginFeature::Flanger => ClapFeature::Flanger,
        PluginFeature::Chorus => ClapFeature::Chorus,
        PluginFeature::Delay => ClapFeature::Delay,
        PluginFeature::Reverb => ClapFeature::Reverb,
        PluginFeature::Tremolo => ClapFeature::Tremolo,
        PluginFeature::Glitch => ClapFeature::Glitch,
        PluginFeature::Utility => ClapFeature::Utility,
        PluginFeature::PitchCorrection => ClapFeature::PitchCorrection,
        PluginFeature::Restoration => ClapFeature::Restoration,
        PluginFeature::MultiEffects => ClapFeature::MultiEffects,
        PluginFeature::Mixing => ClapFeature::Mixing,
        PluginFeature::Mastering => ClapFeature::Mastering,
        PluginFeature::Mono => ClapFeature::Mono,
        PluginFeature::Stereo => ClapFeature::Stereo,
        PluginFeature::Surround => ClapFeature::Surround,
        PluginFeature::Ambisonic => ClapFeature::Ambisonic,
        PluginFeature::Custom(s) => ClapFeature::Custom(s),
    }
}

const fn one() -> NonZeroU32 {
    match NonZeroU32::new(1) {
        Some(v) => v,
        None => unreachable!(),
    }
}

/// Compile-time translation from format-agnostic [`EffectSpec`] constants to `'static` nih-plug slices.
trait NihStaticSpec: EffectSpec {
    const AUX_IN_BUF: [[NonZeroU32; MAX_AUX_BUSES]; MAX_LAYOUTS] = {
        let mut out = [[one(); MAX_AUX_BUSES]; MAX_LAYOUTS];
        let mut li = 0;
        while li < Self::BUS_LAYOUTS.len() && li < MAX_LAYOUTS {
            let layout: &BusLayoutSpec = &Self::BUS_LAYOUTS[li];
            let mut bi = 0;
            while bi < layout.aux_inputs.len() && bi < MAX_AUX_BUSES {
                if let Some(ch) = NonZeroU32::new(layout.aux_inputs[bi].channels) {
                    out[li][bi] = ch;
                }
                bi += 1;
            }
            li += 1;
        }
        out
    };

    const AUX_OUT_BUF: [[NonZeroU32; MAX_AUX_BUSES]; MAX_LAYOUTS] = {
        let mut out = [[one(); MAX_AUX_BUSES]; MAX_LAYOUTS];
        let mut li = 0;
        while li < Self::BUS_LAYOUTS.len() && li < MAX_LAYOUTS {
            let layout: &BusLayoutSpec = &Self::BUS_LAYOUTS[li];
            let mut bi = 0;
            while bi < layout.aux_outputs.len() && bi < MAX_AUX_BUSES {
                if let Some(ch) = NonZeroU32::new(layout.aux_outputs[bi].channels) {
                    out[li][bi] = ch;
                }
                bi += 1;
            }
            li += 1;
        }
        out
    };

    const AUX_IN_NAMES_BUF: [[&'static str; MAX_AUX_BUSES]; MAX_LAYOUTS] = {
        let mut out = [["Aux Input"; MAX_AUX_BUSES]; MAX_LAYOUTS];
        let mut li = 0;
        while li < Self::BUS_LAYOUTS.len() && li < MAX_LAYOUTS {
            let layout: &BusLayoutSpec = &Self::BUS_LAYOUTS[li];
            let mut bi = 0;
            while bi < layout.aux_inputs.len() && bi < MAX_AUX_BUSES {
                if !layout.aux_inputs[bi].name.is_empty() {
                    out[li][bi] = layout.aux_inputs[bi].name;
                }
                bi += 1;
            }
            li += 1;
        }
        out
    };

    const AUX_OUT_NAMES_BUF: [[&'static str; MAX_AUX_BUSES]; MAX_LAYOUTS] = {
        let mut out = [["Aux Output"; MAX_AUX_BUSES]; MAX_LAYOUTS];
        let mut li = 0;
        while li < Self::BUS_LAYOUTS.len() && li < MAX_LAYOUTS {
            let layout: &BusLayoutSpec = &Self::BUS_LAYOUTS[li];
            let mut bi = 0;
            while bi < layout.aux_outputs.len() && bi < MAX_AUX_BUSES {
                if !layout.aux_outputs[bi].name.is_empty() {
                    out[li][bi] = layout.aux_outputs[bi].name;
                }
                bi += 1;
            }
            li += 1;
        }
        out
    };

    const LAYOUTS_BUF: [AudioIOLayout; MAX_LAYOUTS] = {
        let mut out = [AudioIOLayout::const_default(); MAX_LAYOUTS];
        let mut li = 0;
        while li < Self::BUS_LAYOUTS.len() && li < MAX_LAYOUTS {
            let layout = &Self::BUS_LAYOUTS[li];
            let aux_in_len = if layout.aux_inputs.len() < MAX_AUX_BUSES {
                layout.aux_inputs.len()
            } else {
                MAX_AUX_BUSES
            };
            let aux_out_len = if layout.aux_outputs.len() < MAX_AUX_BUSES {
                layout.aux_outputs.len()
            } else {
                MAX_AUX_BUSES
            };
            out[li] = AudioIOLayout {
                main_input_channels: NonZeroU32::new(layout.main_input_channels),
                main_output_channels: NonZeroU32::new(layout.main_output_channels),
                aux_input_ports: Self::AUX_IN_BUF[li].split_at(aux_in_len).0,
                aux_output_ports: Self::AUX_OUT_BUF[li].split_at(aux_out_len).0,
                names: PortNames {
                    layout: None,
                    main_input: if layout.main_input_channels > 0 {
                        Some("Main Input")
                    } else {
                        None
                    },
                    main_output: if layout.main_output_channels > 0 {
                        Some("Main Output")
                    } else {
                        None
                    },
                    aux_inputs: Self::AUX_IN_NAMES_BUF[li].split_at(aux_in_len).0,
                    aux_outputs: Self::AUX_OUT_NAMES_BUF[li].split_at(aux_out_len).0,
                },
            };
            li += 1;
        }
        out
    };

    const LAYOUTS_LEN: usize = if Self::BUS_LAYOUTS.len() < MAX_LAYOUTS {
        Self::BUS_LAYOUTS.len()
    } else {
        MAX_LAYOUTS
    };

    const LAYOUTS_SLICE: &'static [AudioIOLayout] = Self::LAYOUTS_BUF.split_at(Self::LAYOUTS_LEN).0;

    const CLAP_FEATURES_BUF: [ClapFeature; MAX_FEATURES] = {
        let mut out = [ClapFeature::AudioEffect; MAX_FEATURES];
        let mut i = 0;
        while i < Self::FEATURES.len() && i < MAX_FEATURES {
            out[i] = to_clap_feature(Self::FEATURES[i]);
            i += 1;
        }
        out
    };

    const CLAP_FEATURES_LEN: usize = if Self::FEATURES.len() < MAX_FEATURES {
        Self::FEATURES.len()
    } else {
        MAX_FEATURES
    };

    const CLAP_FEATURES_SLICE: &'static [ClapFeature] =
        Self::CLAP_FEATURES_BUF.split_at(Self::CLAP_FEATURES_LEN).0;
}

impl<S: EffectSpec> NihStaticSpec for S {}

#[cfg(feature = "dev-telemetry")]
impl<S: EffectSpec> crate::dev_telemetry::PanelParamSync for GedkParams<S> {
    fn sync_to_link(&self, link: &PanelLink) {
        for (i, slot) in self.slots().iter().enumerate() {
            link.set_param_from_host(i, slot.plain());
        }
    }

    fn plain_to_normalized(&self, index: usize, plain: f64) -> Option<f64> {
        let slot = self.slots().get(index)?;
        // SAFETY: `ptr` points into `self`, which stays alive for this call.
        let norm = unsafe { slot.ptr().preview_normalized(plain as f32) };
        Some(f64::from(norm))
    }

    fn normalized_to_plain(&self, index: usize, normalized: f64) -> Option<f64> {
        let slot = self.slots().get(index)?;
        // SAFETY: `ptr` points into `self`, which stays alive for this call.
        let plain = unsafe { slot.ptr().preview_plain(normalized as f32) };
        Some(f64::from(plain))
    }
}

/// One effect instance as an nih-plug [`Plugin`].
pub struct GedkPlugin<S: EffectSpec> {
    params: Arc<GedkParams<S>>,
    engine: Arc<Mutex<Engine<S>>>,
    link: Arc<PanelLink>,
    reported_latency: AtomicU32,
    midi_in_scratch: Vec<MidiEvent>,
    midi_out_scratch: Vec<MidiOutEvent>,
    sent_notes: SentNotes,
    #[cfg(feature = "dev-telemetry")]
    _dev_telemetry: crate::dev_telemetry::Registration,
}

impl<S: EffectSpec> Default for GedkPlugin<S> {
    fn default() -> Self {
        let link = new_link::<S>();
        let mut eng = Engine::<S>::new(link.clone());
        // Host automation owns parameter changes when hosted via nih-plug.
        eng.set_auto_sync_panel_params(false);
        let engine = Arc::new(Mutex::new(eng));
        let params = Arc::new(GedkParams::new(engine.clone()));
        CAPTURED_RESIZE_TARGET.with(|slot| {
            *slot.borrow_mut() = Some(params.clone() as Arc<dyn HostResizeTarget>);
        });
        Self {
            #[cfg(feature = "dev-telemetry")]
            _dev_telemetry: crate::dev_telemetry::register_for_spec::<S>(
                link.clone(),
                params.clone(),
            ),
            params,
            engine,
            link,
            reported_latency: AtomicU32::new(S::LATENCY),
            midi_in_scratch: Vec::with_capacity(256),
            midi_out_scratch: Vec::with_capacity(256),
            sent_notes: SentNotes::default(),
        }
    }
}

impl<S: EffectSpec> Drop for GedkPlugin<S> {
    fn drop(&mut self) {}
}

impl<S: EffectSpec> GedkPlugin<S> {
    fn sync_params(&self, engine: &mut Engine<S>) {
        for (i, slot) in self.params.slots().iter().enumerate() {
            engine.set_param(i, slot.plain());
        }
    }
}

/// Maximum SysEx payload length forwarded through the nih-plug wrapper.
pub const MAX_SYSEX_BYTES: usize = 512;

/// Fixed-capacity SysEx payload implementing [`nih_plug::midi::sysex::SysExMessage`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GedkSysExMessage {
    pub data: [u8; MAX_SYSEX_BYTES],
    pub len: usize,
}

impl GedkSysExMessage {
    pub fn as_slice(&self) -> &[u8] {
        &self.data[..self.len]
    }
}

impl nih_plug::midi::sysex::SysExMessage for GedkSysExMessage {
    type Buffer = [u8; MAX_SYSEX_BYTES];

    fn from_buffer(buffer: &[u8]) -> Option<Self> {
        if buffer.is_empty() || buffer.len() > MAX_SYSEX_BYTES {
            return None;
        }
        let mut data = [0u8; MAX_SYSEX_BYTES];
        data[..buffer.len()].copy_from_slice(buffer);
        Some(Self {
            data,
            len: buffer.len(),
        })
    }

    fn to_buffer(self) -> (Self::Buffer, usize) {
        (self.data, self.len)
    }
}

fn translate_note_event(event: NoteEvent<GedkSysExMessage>) -> Option<MidiEvent> {
    let timing = event.timing();
    match event {
        NoteEvent::NoteOn {
            channel,
            note,
            velocity,
            ..
        } => Some(MidiEvent {
            sample_offset: timing,
            data: MidiEventData::NoteOn {
                channel,
                key: note,
                velocity: f64::from(velocity),
            },
        }),
        NoteEvent::NoteOff {
            channel,
            note,
            velocity,
            ..
        } => Some(MidiEvent {
            sample_offset: timing,
            data: MidiEventData::NoteOff {
                channel,
                key: note,
                velocity: f64::from(velocity),
            },
        }),
        NoteEvent::MidiCC {
            channel, cc, value, ..
        } => Some(MidiEvent {
            sample_offset: timing,
            data: MidiEventData::ControlChange {
                channel,
                cc,
                value: f64::from(value),
            },
        }),
        NoteEvent::MidiPitchBend { channel, value, .. } => Some(MidiEvent {
            sample_offset: timing,
            data: MidiEventData::PitchBend {
                channel,
                value: f64::from(value) * 2.0 - 1.0,
            },
        }),
        NoteEvent::MidiChannelPressure {
            channel, pressure, ..
        } => Some(MidiEvent {
            sample_offset: timing,
            data: MidiEventData::ChannelAftertouch {
                channel,
                pressure: f64::from(pressure),
            },
        }),
        NoteEvent::PolyPressure {
            channel,
            note,
            pressure,
            ..
        } => Some(MidiEvent {
            sample_offset: timing,
            data: MidiEventData::PolyAftertouch {
                channel,
                key: note,
                pressure: f64::from(pressure),
            },
        }),
        NoteEvent::MidiProgramChange {
            channel, program, ..
        } => Some(MidiEvent {
            sample_offset: timing,
            data: MidiEventData::ProgramChange { channel, program },
        }),
        NoteEvent::MidiSysEx { message, .. } => Some(MidiEvent {
            sample_offset: timing,
            data: MidiEventData::SysEx(message.as_slice().to_vec()),
        }),
        _ => None,
    }
}

fn translate_midi_out(ev: &MidiOutEvent) -> Option<NoteEvent<GedkSysExMessage>> {
    let parsed = MidiEvent::from_raw(ev.sample_offset, &ev.bytes)?;
    match parsed.data {
        MidiEventData::NoteOn {
            channel,
            key,
            velocity,
        } => Some(NoteEvent::NoteOn {
            timing: ev.sample_offset,
            voice_id: None,
            channel,
            note: key,
            velocity: velocity as f32,
        }),
        MidiEventData::NoteOff {
            channel,
            key,
            velocity,
        } => Some(NoteEvent::NoteOff {
            timing: ev.sample_offset,
            voice_id: None,
            channel,
            note: key,
            velocity: velocity as f32,
        }),
        MidiEventData::ControlChange { channel, cc, value } => Some(NoteEvent::MidiCC {
            timing: ev.sample_offset,
            channel,
            cc,
            value: value as f32,
        }),
        MidiEventData::PitchBend { channel, value } => Some(NoteEvent::MidiPitchBend {
            timing: ev.sample_offset,
            channel,
            value: ((value + 1.0) * 0.5).clamp(0.0, 1.0) as f32,
        }),
        MidiEventData::ChannelAftertouch { channel, pressure } => {
            Some(NoteEvent::MidiChannelPressure {
                timing: ev.sample_offset,
                channel,
                pressure: pressure as f32,
            })
        }
        MidiEventData::PolyAftertouch {
            channel,
            key,
            pressure,
        } => Some(NoteEvent::PolyPressure {
            timing: ev.sample_offset,
            voice_id: None,
            channel,
            note: key,
            pressure: pressure as f32,
        }),
        MidiEventData::ProgramChange { channel, program } => Some(NoteEvent::MidiProgramChange {
            timing: ev.sample_offset,
            channel,
            program,
        }),
        MidiEventData::SysEx(bytes) => {
            <GedkSysExMessage as nih_plug::midi::sysex::SysExMessage>::from_buffer(&bytes).map(
                |message| NoteEvent::MidiSysEx {
                    timing: ev.sample_offset,
                    message,
                },
            )
        }
        _ => None,
    }
}

/// The notes and the sustain pedals that a plug-in sent to its host and did not end.
///
/// The device and the gate of a voice have a fixed room for MIDI, and each drops a
/// message that finds none. The dropped message can be a NoteOff or the release of a
/// pedal. So when the engine reports a dropped message, the plug-in ends each note that
/// it sent and lifts each pedal that it sent down, and no note hangs in the host.
///
/// It sends a NoteOff for each note, and not the control change "all notes off". Each
/// host and each instrument ends a note on its NoteOff. A receiver may ignore "all notes
/// off", and a note event of CLAP has no form for it.
#[derive(Default)]
struct SentNotes {
    /// One bit for each note of each channel.
    held: [u128; 16],
    /// One bit for each channel.
    pedal_down: u16,
}

impl SentNotes {
    /// Records an event that the plug-in sends to its host.
    fn track(&mut self, event: &NoteEvent<GedkSysExMessage>) {
        match *event {
            NoteEvent::NoteOn { channel, note, .. } => {
                self.held[usize::from(channel & 0x0F)] |= 1 << (note & 0x7F);
            }
            NoteEvent::NoteOff { channel, note, .. } => {
                self.held[usize::from(channel & 0x0F)] &= !(1 << (note & 0x7F));
            }
            NoteEvent::MidiCC {
                channel,
                cc: 64,
                value,
                ..
            } => {
                let bit = 1 << (channel & 0x0F);
                if value >= 0.5 {
                    self.pedal_down |= bit;
                } else {
                    self.pedal_down &= !bit;
                }
            }
            _ => {}
        }
    }

    /// Lifts each pedal and ends each note on sample `timing`, and forgets them.
    fn end_all(&mut self, timing: u32, send: &mut dyn FnMut(NoteEvent<GedkSysExMessage>)) {
        for channel in 0..16u8 {
            if self.pedal_down & (1 << channel) != 0 {
                send(NoteEvent::MidiCC {
                    timing,
                    channel,
                    cc: 64,
                    value: 0.0,
                });
            }
            let held = self.held[usize::from(channel)];
            for note in (0..128u8).filter(|note| held & (1 << note) != 0) {
                send(NoteEvent::NoteOff {
                    timing,
                    voice_id: None,
                    channel,
                    note,
                    velocity: 0.0,
                });
            }
        }
        *self = Self::default();
    }
}

/// Sends the MIDI of one chunk of a block to the host. `events` and `dropped` are those
/// of the last [`Engine::run`], and the chunk starts on sample `chunk_start` of the block.
///
/// When the run dropped a message, the plug-in ends the notes that it sent on the last
/// sample of the chunk. [`SentNotes`] says why.
fn forward_midi_out(
    sent: &mut SentNotes,
    events: &[MidiOutEvent],
    dropped: u32,
    chunk_start: usize,
    chunk_len: usize,
    send: &mut dyn FnMut(NoteEvent<GedkSysExMessage>),
) {
    for out_ev in events {
        let mut adjusted = out_ev.clone();
        adjusted.sample_offset = (chunk_start as u32).saturating_add(out_ev.sample_offset);
        if let Some(note_ev) = translate_midi_out(&adjusted) {
            sent.track(&note_ev);
            send(note_ev);
        }
    }
    if dropped > 0 {
        let last_sample = (chunk_start + chunk_len).saturating_sub(1) as u32;
        sent.end_all(last_sample, send);
    }
}

fn transport_from_nih(t: &Transport) -> TransportInfo {
    let play_state = if t.recording && t.playing {
        5
    } else if t.playing {
        1
    } else {
        0
    };
    TransportInfo {
        tempo: t.tempo.unwrap_or(120.0),
        play_state,
        play_position: t.pos_seconds().unwrap_or(0.0),
        beat_position: t.pos_beats().unwrap_or(0.0),
        ts_num: t.time_sig_numerator.unwrap_or(4),
        ts_denom: t.time_sig_denominator.unwrap_or(4),
    }
}

fn raw_parent_from_nih(parent: ParentWindowHandle) -> RawParentWindow {
    match parent {
        ParentWindowHandle::AppKitNsView(ns_view) => RawParentWindow::AppKit(ns_view),
        ParentWindowHandle::Win32Hwnd(hwnd) => RawParentWindow::Win32(hwnd),
        ParentWindowHandle::X11Window(window) => RawParentWindow::X11 {
            window: u64::from(window),
            display: std::ptr::null_mut(),
        },
    }
}

impl<S: EffectSpec> Plugin for GedkPlugin<S> {
    const NAME: &'static str = S::NAME;
    const VENDOR: &'static str = S::VENDOR;
    const URL: &'static str = S::URL;
    const EMAIL: &'static str = S::EMAIL;
    const VERSION: &'static str = S::VERSION;
    const AUDIO_IO_LAYOUTS: &'static [AudioIOLayout] = S::LAYOUTS_SLICE;
    const MIDI_INPUT: MidiConfig = to_nih_midi(S::MIDI_INPUT);
    const MIDI_OUTPUT: MidiConfig = to_nih_midi(S::MIDI_OUTPUT);
    const SAMPLE_ACCURATE_AUTOMATION: bool = true;

    type SysExMessage = GedkSysExMessage;
    type BackgroundTask = ();

    fn params(&self) -> Arc<dyn Params> {
        self.params.clone()
    }

    fn editor(&mut self, _async_executor: AsyncExecutor<Self>) -> Option<Box<dyn Editor>> {
        #[cfg(feature = "gedk")]
        if S::GEDK_PANEL.is_some() {
            // Never retain `AsyncExecutor` inside the editor: it holds a strong `Arc<Wrapper>`
            // back to this plugin instance, which would form a reference cycle and leak every
            // instance with an editor.
            return Some(Box::new(GedkEditor::<S> {
                params: self.params.clone(),
                link: self.link.clone(),
                scale: AtomicU64::new(0),
            }));
        }
        None
    }

    fn initialize(
        &mut self,
        _layout: &AudioIOLayout,
        config: &BufferConfig,
        context: &mut impl InitContext<Self>,
    ) -> bool {
        let Ok(mut engine) = self.engine.lock() else {
            return false;
        };
        self.sync_params(&mut engine);
        engine.prepare(
            f64::from(config.sample_rate),
            config.max_buffer_size as usize,
        );
        let lat = engine.latency_samples();
        self.reported_latency.store(lat, Ordering::Relaxed);
        context.set_latency_samples(lat);
        true
    }

    fn reset(&mut self) {
        // The host ends its notes on a reset, so the plug-in forgets the notes that it sent.
        self.sent_notes = SentNotes::default();
        if let Ok(mut engine) = self.engine.lock() {
            self.sync_params(&mut engine);
            engine.reset();
        }
    }

    fn process(
        &mut self,
        buffer: &mut Buffer,
        aux: &mut AuxiliaryBuffers,
        context: &mut impl ProcessContext<Self>,
    ) -> ProcessStatus {
        #[cfg(feature = "inspector")]
        let _scope = crate::inspector::AudioScope::enter();

        let Ok(mut engine) = self.engine.lock() else {
            return ProcessStatus::Normal;
        };
        self.sync_params(&mut engine);
        engine.set_transport(transport_from_nih(context.transport()));

        let frames = buffer.samples();
        self.midi_in_scratch.clear();
        while let Some(ev) = context.next_event() {
            if let Some(m) = translate_note_event(ev) {
                self.midi_in_scratch.push(m);
            }
        }

        // Process in chunks of `engine.max_block()` without allocating on the audio thread.
        let main_channels = buffer.as_slice();
        let max_block = engine.max_block().max(1);
        let mut pos = 0usize;
        self.midi_out_scratch.clear();

        while pos < frames {
            let n = (frames - pos).min(max_block);

            // Copy main + auxiliary input channels into engine input scratch.
            let mut flat_in = 0usize;
            for ch in main_channels.iter() {
                if let Some(dst) = engine.input_mut(flat_in) {
                    for (d, &s) in dst[..n].iter_mut().zip(&ch[pos..pos + n]) {
                        *d = f64::from(s);
                    }
                }
                flat_in += 1;
            }
            for aux_in in aux.inputs.iter_mut() {
                for ch in aux_in.as_slice().iter() {
                    if let Some(dst) = engine.input_mut(flat_in) {
                        for (d, &s) in dst[..n].iter_mut().zip(&ch[pos..pos + n]) {
                            *d = f64::from(s);
                        }
                    }
                    flat_in += 1;
                }
            }
            while flat_in < engine.num_inputs() {
                if let Some(dst) = engine.input_mut(flat_in) {
                    dst[..n].fill(0.0);
                }
                flat_in += 1;
            }

            // Deliver MIDI events falling in `[pos, pos + n)` with exact relative sample offsets.
            for ev in &self.midi_in_scratch {
                let off = ev.sample_offset as usize;
                if off >= pos && off < pos + n {
                    let mut local = ev.clone();
                    local.sample_offset = (off - pos) as u32;
                    engine.push_midi_event(local);
                }
            }

            engine.run(n);

            // Copy engine output channels back to main + auxiliary output buffers.
            let mut flat_out = 0usize;
            for ch in main_channels.iter_mut() {
                match engine.output(flat_out) {
                    Some(src) => {
                        for (d, &s) in ch[pos..pos + n].iter_mut().zip(&src[..n]) {
                            *d = s as f32;
                        }
                    }
                    None => ch[pos..pos + n].fill(0.0),
                }
                flat_out += 1;
            }
            for aux_out in aux.outputs.iter_mut() {
                for ch in aux_out.as_slice().iter_mut() {
                    match engine.output(flat_out) {
                        Some(src) => {
                            for (d, &s) in ch[pos..pos + n].iter_mut().zip(&src[..n]) {
                                *d = s as f32;
                            }
                        }
                        None => ch[pos..pos + n].fill(0.0),
                    }
                    flat_out += 1;
                }
            }

            if S::MIDI_OUTPUT.is_enabled() {
                forward_midi_out(
                    &mut self.sent_notes,
                    engine.last_midi_out(),
                    engine.last_midi_dropped(),
                    pos,
                    n,
                    &mut |event| context.send_event(event),
                );
            }

            pos += n;
        }

        engine.publish_telemetry();

        let live_lat = engine.latency_samples();
        if self.reported_latency.swap(live_lat, Ordering::Relaxed) != live_lat {
            context.set_latency_samples(live_lat);
        }

        match engine.tail_samples() {
            0 => ProcessStatus::Normal,
            u32::MAX => ProcessStatus::KeepAlive,
            n => ProcessStatus::Tail(n),
        }
    }
}

impl<S: EffectSpec> ClapPlugin for GedkPlugin<S> {
    const CLAP_ID: &'static str = S::CLAP_ID;
    const CLAP_DESCRIPTION: Option<&'static str> = Some(S::DESCRIPTION);
    const CLAP_MANUAL_URL: Option<&'static str> = None;
    const CLAP_SUPPORT_URL: Option<&'static str> = None;
    const CLAP_FEATURES: &'static [ClapFeature] = S::CLAP_FEATURES_SLICE;
}

/// nih-plug editor hosting a Rust `gedk` panel (`<entry>.panel.rs`).
struct GedkEditor<S: EffectSpec> {
    params: Arc<GedkParams<S>>,
    link: Arc<PanelLink>,
    /// Host scale factor as `f64` bits; `0` means use the system factor.
    scale: AtomicU64,
}

impl<S: EffectSpec> Editor for GedkEditor<S> {
    fn spawn(
        &self,
        parent: ParentWindowHandle,
        context: Arc<dyn GuiContext>,
    ) -> Box<dyn Any + Send> {
        let bits = self.scale.load(Ordering::Relaxed);
        let scale = (bits != 0).then(|| f64::from_bits(bits));
        let n = S::PARAMS.len();
        let initial_size = self.params.editor_size();
        self.params.clear_pending_gui_resizes();
        let backend = NihBackend::<S> {
            params: self.params.clone(),
            context,
            gui_thread_id: std::thread::current().id(),
            pending: vec![None; n],
            in_gesture: vec![false; n],
            seen_restored_rev: self.params.editor_size_restored_rev(),
            current_live_size: Arc::new(AtomicU64::new(pack_editor_size(
                initial_size.0,
                initial_size.1,
            ))),
            gui_wakeup_needed: false,
        };
        #[cfg(feature = "gedk")]
        if let Some(spec) = S::GEDK_PANEL {
            let port = crate::gedk_editor::LinkPort::for_spec::<S>(self.link.clone());
            return match crate::gedk_editor::open_editor(
                raw_parent_from_nih(parent),
                spec,
                self.link.clone(),
                port,
                backend,
                scale,
            ) {
                Some(handle) => Box::new(handle),
                None => Box::new(()),
            };
        }
        let _ = (parent, scale, backend);
        Box::new(())
    }

    fn size(&self) -> (u32, u32) {
        self.params.editor_size()
    }

    fn set_scale_factor(&self, factor: f32) -> bool {
        self.scale
            .store(f64::from(factor).to_bits(), Ordering::Relaxed);
        true
    }

    fn param_value_changed(&self, _id: &str, _normalized_value: f32) {}

    fn param_modulation_changed(&self, _id: &str, _modulation_offset: f32) {}

    fn param_values_changed(&self) {}
}

/// Forwards panel gestures and resize requests to the host through nih-plug's [`GuiContext`].
struct NihBackend<S: EffectSpec> {
    params: Arc<GedkParams<S>>,
    context: Arc<dyn GuiContext>,
    gui_thread_id: ThreadId,
    pending: Vec<Option<(f64, u32)>>,
    in_gesture: Vec<bool>,
    seen_restored_rev: u64,
    current_live_size: Arc<AtomicU64>,
    gui_wakeup_needed: bool,
}

impl<S: EffectSpec> NihBackend<S> {
    fn live_size(&self) -> (u32, u32) {
        unpack_editor_size(self.current_live_size.load(Ordering::Acquire))
    }

    fn set_live_size(&self, w: u32, h: u32) {
        self.current_live_size
            .store(pack_editor_size(w, h), Ordering::Release);
    }

    /// Negotiates a logical resize on the host GUI thread.
    ///
    /// When a format-specific [`HostResizeRequester`] is installed (VST3 `GedkVst3View`),
    /// invokes `IPlugFrame::resizeView` with the outer `IPlugView` pointer and checks both
    /// `tresult == kResultOk` and whether `onSize` synchronously committed the new size.
    /// If `resizeView` returns `kResultOk` without calling `onSize`, the live dimensions
    /// and persisted size stay at `prev` until `onSize` actually fires.
    ///
    /// When `disallow_nih_resize_fallback` is set (wrapped VST3 instance) and no outer
    /// requester is active, refuses to fall back to `nih-plug`'s `GuiContext::request_resize()`
    /// so the inner `WrapperView` pointer is never passed to `IPlugFrame::resizeView`.
    fn negotiate_host_resize(
        &mut self,
        desired: (u32, u32),
        prev: (u32, u32),
    ) -> Option<(u32, u32)> {
        if let Some(requester) = self.params.host_resize_requester() {
            self.params.set_editor_size(prev.0, prev.1);
            let seq_before = self.params.host_resize_seq();
            if requester(desired.0, desired.1) && self.params.host_resize_seq() != seq_before {
                let committed = self.params.editor_size();
                self.set_live_size(committed.0, committed.1);
                Some(committed)
            } else {
                // Either rejected (`tresult != kResultOk`) or accepted without calling `onSize`:
                // keep `prev` honest until `onSize` actually commits the host's frame size.
                self.params.set_editor_size(prev.0, prev.1);
                None
            }
        } else if self.params.disallow_nih_resize_fallback() {
            self.params.set_editor_size(prev.0, prev.1);
            None
        } else {
            let next = self.params.set_editor_size(desired.0, desired.1);
            if self.context.request_resize() {
                self.set_live_size(next.0, next.1);
                Some(next)
            } else {
                self.params.set_editor_size(prev.0, prev.1);
                None
            }
        }
    }
}

impl<S: EffectSpec> PanelBackend for NihBackend<S> {
    fn sync(&mut self, link: &PanelLink) {
        for (i, slot) in self.params.slots().iter().enumerate() {
            let value = slot.plain();
            match &mut self.pending[i] {
                Some((sent, waited)) => {
                    let settled = (value - *sent).abs() <= 1e-6 * sent.abs().max(1.0);
                    if settled || *waited > 30 {
                        self.pending[i] = None;
                        link.ack_panel_edits(i);
                        link.set_param_from_host(i, value);
                    } else {
                        *waited += 1;
                    }
                }
                None => {
                    link.set_param_from_host(i, value);
                }
            }
        }
    }

    fn gesture(&mut self, event: GestureEvent) {
        let i = event.param as usize;
        let Some(slot) = self.params.slots().get(i) else {
            return;
        };
        let ptr = slot.ptr();
        // SAFETY: `ptr` points into `self.params`, which outlives this call.
        unsafe {
            match event.kind {
                GestureKind::Begin => {
                    self.context.raw_begin_set_parameter(ptr);
                    self.in_gesture[i] = true;
                }
                GestureKind::Change => {
                    let normalized = ptr.preview_normalized(event.value as f32);
                    let lone = !self.in_gesture[i];
                    if lone {
                        self.context.raw_begin_set_parameter(ptr);
                    }
                    self.context.raw_set_parameter_normalized(ptr, normalized);
                    if lone {
                        self.context.raw_end_set_parameter(ptr);
                    }
                    self.pending[i] = Some((f64::from(ptr.preview_plain(normalized)), 0));
                }
                GestureKind::End => {
                    self.context.raw_end_set_parameter(ptr);
                    self.in_gesture[i] = false;
                }
            }
        }
    }

    fn resize_min_size(&self) -> Option<(u32, u32)> {
        S::UI_SIZES.map(|_| MIN_EDITOR_SIZE)
    }

    fn request_resize(&mut self, width: u32, height: u32) -> Option<(u32, u32)> {
        S::UI_SIZES?;
        let prev = self.live_size();
        let desired = clamp_editor_size::<S>(width, height);
        if desired == prev {
            return Some(desired);
        }
        if std::thread::current().id() != self.gui_thread_id {
            // Off-GUI-thread (e.g. Linux Canvas worker thread): never call host resize
            // APIs or `request_callback` while the backend mutex is held; queue the resize
            // and let `PanelWindowCoordinator` fire the wakeup trigger after unlocking.
            self.params
                .queue_off_thread_resize_deferred(desired.0, desired.1);
            self.gui_wakeup_needed = true;
            return None;
        }
        self.negotiate_host_resize(desired, prev)
    }

    fn on_host_resize(&mut self, width: u32, height: u32) {
        if S::UI_SIZES.is_some() {
            let clamped = self.params.set_editor_size(width, height);
            self.set_live_size(clamped.0, clamped.1);
        }
    }

    fn take_restored_size(&mut self) -> Option<(u32, u32)> {
        S::UI_SIZES?;
        let rev = self.params.editor_size_restored_rev();
        if rev == self.seen_restored_rev {
            return None;
        }
        if std::thread::current().id() != self.gui_thread_id {
            // Leave `seen_restored_rev` un-bumped and flag the deferred host GUI-thread
            // wakeup so `PanelWindowCoordinator` fires it after releasing `backend`.
            self.params.queue_off_thread_restore_deferred();
            self.gui_wakeup_needed = true;
            return None;
        }
        self.seen_restored_rev = rev;
        let prev = self.live_size();
        let desired = self.params.editor_size();
        if desired == prev {
            return None;
        }
        self.negotiate_host_resize(desired, prev)
    }

    fn drain_pending_gui_resizes(&mut self) -> Option<(u32, u32)> {
        S::UI_SIZES?;
        if std::thread::current().id() != self.gui_thread_id {
            return None;
        }
        let mut applied = None;
        if self.params.take_pending_gui_restore()
            && let Some(sz) = self.take_restored_size()
        {
            applied = Some(sz);
        }
        if let Some((w, h)) = self.params.take_pending_gui_resize()
            && let Some(sz) = self.request_resize(w, h)
        {
            applied = Some(sz);
        }
        applied
    }

    fn take_gui_wakeup_needed(&mut self) -> bool {
        std::mem::replace(&mut self.gui_wakeup_needed, false)
    }

    fn gui_wakeup_trigger(&self) -> Option<Arc<dyn Fn() + Send + Sync>> {
        self.params.gui_callback_trigger()
    }
}

#[cfg(test)]
mod tests {
    use nih_plug::midi::sysex::SysExMessage;
    use nih_plug::prelude::{NoteEvent, Plugin};

    use super::*;
    use crate::testing::{MonoSpec, SidechainSpec};

    #[test]
    fn nih_plugin_enables_sample_accurate_automation_and_populates_bus_port_names() {
        assert!(<GedkPlugin<MonoSpec> as Plugin>::SAMPLE_ACCURATE_AUTOMATION);
        let layouts = <GedkPlugin<SidechainSpec> as Plugin>::AUDIO_IO_LAYOUTS;
        assert_eq!(layouts.len(), 1);
        assert_eq!(layouts[0].names.main_input, Some("Main Input"));
        assert_eq!(layouts[0].names.main_output, Some("Main Output"));
        assert_eq!(layouts[0].names.aux_inputs, &["Sidechain"]);
    }

    /// The events that the plug-in sends to its host for one chunk of 32 frames.
    fn forwarded(
        sent: &mut SentNotes,
        events: &[MidiOutEvent],
        dropped: u32,
        chunk_start: usize,
    ) -> Vec<NoteEvent<GedkSysExMessage>> {
        let mut to_host = Vec::new();
        forward_midi_out(sent, events, dropped, chunk_start, 32, &mut |event| {
            to_host.push(event)
        });
        to_host
    }

    #[test]
    fn a_plug_in_ends_the_notes_that_it_sent_when_the_engine_dropped_a_message() {
        let mut sent = SentNotes::default();
        let note_off = |timing, channel, note| NoteEvent::NoteOff {
            timing,
            voice_id: None,
            channel,
            note,
            velocity: 0.0,
        };

        // Chunk 1: two notes start, one of them ends, and the pedal of channel 2 goes down.
        let events = [
            MidiOutEvent::from_slice(0, &[0x90, 72, 100]),
            MidiOutEvent::from_slice(1, &[0x91, 60, 100]),
            MidiOutEvent::from_slice(2, &[0xB1, 64, 127]),
            MidiOutEvent::from_slice(3, &[0x80, 72, 0]),
            MidiOutEvent::from_slice(4, &[0x90, 74, 100]),
        ];
        assert_eq!(forwarded(&mut sent, &events, 0, 0).len(), 5);

        // Chunk 2: the engine reports a dropped message. It may be a NoteOff, so the
        // plug-in lifts the pedal and ends each note that it sent and did not end, on the
        // last sample of the chunk.
        let recovery = forwarded(&mut sent, &[], 1, 32);
        assert_eq!(
            recovery,
            [
                note_off(63, 0, 74),
                NoteEvent::MidiCC {
                    timing: 63,
                    channel: 1,
                    cc: 64,
                    value: 0.0,
                },
                note_off(63, 1, 60),
            ]
        );

        // The plug-in ends a note one time.
        assert_eq!(forwarded(&mut sent, &[], 1, 64), []);
    }

    #[test]
    fn sysex_and_sample_accurate_midi_events_round_trip_through_nih_wrapper() {
        let payload = [0xF0, 0x7E, 0x7F, 0x09, 0x01, 0xF7];
        let msg = GedkSysExMessage::from_buffer(&payload).expect("valid sysex");
        assert_eq!(msg.as_slice(), &payload);

        let note_ev = NoteEvent::MidiSysEx {
            timing: 19,
            message: msg,
        };
        let midi_ev = translate_note_event(note_ev).expect("translate sysex");
        assert_eq!(midi_ev.sample_offset, 19);
        assert_eq!(midi_ev.data, MidiEventData::SysEx(payload.to_vec()));

        let out_ev = MidiOutEvent::from_slice(23, &payload);
        let back = translate_midi_out(&out_ev).expect("translate sysex out");
        assert_eq!(back.timing(), 23);
        match back {
            NoteEvent::MidiSysEx { timing, message } => {
                assert_eq!(timing, 23);
                assert_eq!(message.as_slice(), &payload);
            }
            other => panic!("expected MidiSysEx, got {other:?}"),
        }

        // NoteOn preserves exact sample offset.
        let note_on = translate_note_event(NoteEvent::NoteOn {
            timing: 41,
            voice_id: None,
            channel: 2,
            note: 64,
            velocity: 0.5,
        })
        .expect("translate NoteOn");
        assert_eq!(note_on.sample_offset, 41);
    }

    struct ResizableGridSpec;

    impl EffectSpec for ResizableGridSpec {
        type Dsp = crate::testing::FakeNativeDsp;
        const NAME: &'static str = "Resizable Grid";
        const VENDOR: &'static str = "gedk";
        const VERSION: &'static str = "0.1.0";
        const DESCRIPTION: &'static str = "PluginGrid resizable spec";
        const CLAP_ID: &'static str = "test.resizable.grid";
        const LV2_URI: &'static str = "urn:test:resizable-grid";
        const VST3_CLASS_ID: [u8; 16] = *b"ResizeGridTest01";
        const BUS_LAYOUTS: &'static [BusLayoutSpec] = &[BusLayoutSpec::mono()];
        const PARAMS: &'static [crate::spec::ParamSpec] = crate::testing::SPEC_PARAMS;
        const UI_SIZE: Option<(u32, u32)> = Some((640, 420));
        const UI_SIZES: Option<gedk_fx_spec::PanelSizes> = Some(gedk_fx_spec::PanelSizes {
            sm: (240, 168),
            md: (640, 420),
            lg: (920, 560),
        });
    }

    struct FixedPanelSpec;

    impl EffectSpec for FixedPanelSpec {
        type Dsp = crate::testing::FakeNativeDsp;
        const NAME: &'static str = "Fixed Panel";
        const VENDOR: &'static str = "gedk";
        const VERSION: &'static str = "0.1.0";
        const DESCRIPTION: &'static str = "Fixed size spec";
        const CLAP_ID: &'static str = "test.fixed.panel";
        const LV2_URI: &'static str = "urn:test:fixed-panel";
        const VST3_CLASS_ID: [u8; 16] = *b"FixedPanelTest01";
        const BUS_LAYOUTS: &'static [BusLayoutSpec] = &[BusLayoutSpec::mono()];
        const PARAMS: &'static [crate::spec::ParamSpec] = crate::testing::SPEC_PARAMS;
        const UI_SIZE: Option<(u32, u32)> = Some((320, 120));
        const UI_SIZES: Option<gedk_fx_spec::PanelSizes> = None;
    }

    struct MockGuiContext {
        accept_resize: std::sync::atomic::AtomicBool,
        resize_calls: AtomicU32,
        last_seen_size: Mutex<Option<(u32, u32)>>,
        call_threads: Mutex<Vec<ThreadId>>,
        size_reader: Box<dyn Fn() -> (u32, u32) + Send + Sync>,
    }

    impl GuiContext for MockGuiContext {
        fn plugin_api(&self) -> PluginApi {
            PluginApi::Clap
        }

        fn request_resize(&self) -> bool {
            self.resize_calls.fetch_add(1, Ordering::Relaxed);
            self.call_threads
                .lock()
                .unwrap()
                .push(std::thread::current().id());
            *self.last_seen_size.lock().unwrap() = Some((self.size_reader)());
            self.accept_resize.load(Ordering::Acquire)
        }

        unsafe fn raw_begin_set_parameter(&self, _param: ParamPtr) {}
        unsafe fn raw_set_parameter_normalized(&self, _param: ParamPtr, _normalized: f32) {}
        unsafe fn raw_end_set_parameter(&self, _param: ParamPtr) {}

        fn get_state(&self) -> PluginState {
            PluginState {
                version: String::new(),
                params: std::collections::BTreeMap::new(),
                fields: std::collections::BTreeMap::new(),
            }
        }

        fn set_state(&self, _state: PluginState) {}
    }

    #[test]
    fn resizable_plugin_grid_editor_clamps_negotiates_and_persists_size() {
        let plugin = GedkPlugin::<ResizableGridSpec>::default();
        let params = plugin.params.clone();
        let link = plugin.link.clone();
        let editor = GedkEditor::<ResizableGridSpec> {
            params: params.clone(),
            link,
            scale: AtomicU64::new(0),
        };
        assert_eq!(editor.size(), (640, 420));

        let params_for_ctx = params.clone();
        let ctx = Arc::new(MockGuiContext {
            accept_resize: std::sync::atomic::AtomicBool::new(true),
            resize_calls: AtomicU32::new(0),
            last_seen_size: Mutex::new(None),
            call_threads: Mutex::new(Vec::new()),
            size_reader: Box::new(move || params_for_ctx.editor_size()),
        });
        let init_size = params.editor_size();
        let mut backend = NihBackend::<ResizableGridSpec> {
            params: params.clone(),
            context: ctx.clone(),
            gui_thread_id: std::thread::current().id(),
            pending: vec![None; ResizableGridSpec::PARAMS.len()],
            in_gesture: vec![false; ResizableGridSpec::PARAMS.len()],
            seen_restored_rev: params.editor_size_restored_rev(),
            current_live_size: Arc::new(AtomicU64::new(pack_editor_size(init_size.0, init_size.1))),
            gui_wakeup_needed: false,
        };
        assert_eq!(backend.resize_min_size(), Some(MIN_EDITOR_SIZE));

        // Grow from md to lg.
        assert_eq!(backend.request_resize(900, 540), Some((900, 540)));
        assert_eq!(editor.size(), (900, 540));
        assert_eq!(*ctx.last_seen_size.lock().unwrap(), Some((900, 540)));
        assert_eq!(ctx.resize_calls.load(Ordering::Relaxed), 1);

        // Shrink below 480x320 clamps to minimum so the editor never enters sm.
        assert_eq!(backend.request_resize(300, 150), Some((480, 320)));
        assert_eq!(editor.size(), (480, 320));

        // Rejected host resize reverts Editor::size() back to the previous size.
        ctx.accept_resize.store(false, Ordering::Release);
        assert_eq!(backend.request_resize(1000, 700), None);
        assert_eq!(editor.size(), (480, 320));

        // Persist lg size and restore into a fresh plugin instance.
        ctx.accept_resize.store(true, Ordering::Release);
        assert_eq!(backend.request_resize(920, 560), Some((920, 560)));
        let saved = params.serialize_fields();
        assert_eq!(
            saved
                .get(crate::params::EDITOR_SIZE_KEY)
                .map(String::as_str),
            Some("920x560")
        );

        let restored_plugin = GedkPlugin::<ResizableGridSpec>::default();
        assert_eq!(restored_plugin.params.editor_size(), (640, 420));
        restored_plugin.params.deserialize_fields(&saved);
        assert_eq!(restored_plugin.params.editor_size(), (920, 560));

        // Restoring an undersized saved box clamps to >= 480x320.
        let mut too_small = std::collections::BTreeMap::new();
        too_small.insert(
            crate::params::EDITOR_SIZE_KEY.to_string(),
            "240x168".to_string(),
        );
        restored_plugin.params.deserialize_fields(&too_small);
        assert_eq!(restored_plugin.params.editor_size(), (480, 320));

        // Restoring state with no saved size falls back to UI_SIZE (md).
        restored_plugin
            .params
            .deserialize_fields(&std::collections::BTreeMap::new());
        assert_eq!(restored_plugin.params.editor_size(), (640, 420));

        // Restoring a different saved size while an editor backend is open surfaces it via take_restored_size.
        let mut alt_saved = std::collections::BTreeMap::new();
        alt_saved.insert(
            crate::params::EDITOR_SIZE_KEY.to_string(),
            "880x520".to_string(),
        );
        params.deserialize_fields(&alt_saved);
        assert_eq!(backend.take_restored_size(), Some((880, 520)));
        assert_eq!(backend.take_restored_size(), None);
        let _ = plugin.params();
    }

    #[test]
    fn fixed_size_panel_without_ui_sizes_stays_non_resizable() {
        let plugin = GedkPlugin::<FixedPanelSpec>::default();
        let params = plugin.params.clone();
        assert_eq!(params.editor_size(), (320, 120));
        assert!(params.serialize_fields().is_empty());

        let params_for_ctx = params.clone();
        let ctx = Arc::new(MockGuiContext {
            accept_resize: std::sync::atomic::AtomicBool::new(true),
            resize_calls: AtomicU32::new(0),
            last_seen_size: Mutex::new(None),
            call_threads: Mutex::new(Vec::new()),
            size_reader: Box::new(move || params_for_ctx.editor_size()),
        });
        let init_size = params.editor_size();
        let mut backend = NihBackend::<FixedPanelSpec> {
            params: params.clone(),
            context: ctx.clone(),
            gui_thread_id: std::thread::current().id(),
            pending: vec![None; FixedPanelSpec::PARAMS.len()],
            in_gesture: vec![false; FixedPanelSpec::PARAMS.len()],
            seen_restored_rev: params.editor_size_restored_rev(),
            current_live_size: Arc::new(AtomicU64::new(pack_editor_size(init_size.0, init_size.1))),
            gui_wakeup_needed: false,
        };
        assert_eq!(backend.resize_min_size(), None);
        assert_eq!(backend.request_resize(900, 540), None);
        backend.on_host_resize(900, 540);
        assert_eq!(params.editor_size(), (320, 120));
        assert_eq!(ctx.resize_calls.load(Ordering::Relaxed), 0);

        let mut injected = std::collections::BTreeMap::new();
        injected.insert(
            crate::params::EDITOR_SIZE_KEY.to_string(),
            "900x540".to_string(),
        );
        params.deserialize_fields(&injected);
        assert_eq!(params.editor_size(), (320, 120));
    }

    #[test]
    fn nih_live_state_restore_reverts_when_host_rejects_resize() {
        let plugin = GedkPlugin::<ResizableGridSpec>::default();
        let params = plugin.params.clone();
        let params_for_ctx = params.clone();
        let ctx = Arc::new(MockGuiContext {
            accept_resize: std::sync::atomic::AtomicBool::new(false),
            resize_calls: AtomicU32::new(0),
            last_seen_size: Mutex::new(None),
            call_threads: Mutex::new(Vec::new()),
            size_reader: Box::new(move || params_for_ctx.editor_size()),
        });
        let init_size = params.editor_size();
        assert_eq!(init_size, (640, 420));
        let mut backend = NihBackend::<ResizableGridSpec> {
            params: params.clone(),
            context: ctx.clone(),
            gui_thread_id: std::thread::current().id(),
            pending: vec![None; ResizableGridSpec::PARAMS.len()],
            in_gesture: vec![false; ResizableGridSpec::PARAMS.len()],
            seen_restored_rev: params.editor_size_restored_rev(),
            current_live_size: Arc::new(AtomicU64::new(pack_editor_size(init_size.0, init_size.1))),
            gui_wakeup_needed: false,
        };

        let mut restored = std::collections::BTreeMap::new();
        restored.insert(
            crate::params::EDITOR_SIZE_KEY.to_string(),
            "920x560".to_string(),
        );
        params.deserialize_fields(&restored);

        // Host rejects the resize: take_restored_size returns None and reverts params back to
        // the unchanged live editor size (640x420) instead of resizing or clipping the window.
        assert_eq!(backend.take_restored_size(), None);
        assert_eq!(ctx.resize_calls.load(Ordering::Relaxed), 1);
        assert_eq!(*ctx.last_seen_size.lock().unwrap(), Some((920, 560)));
        assert_eq!(params.editor_size(), (640, 420));
        assert_eq!(backend.live_size(), (640, 420));
    }

    #[test]
    fn nih_backend_never_calls_host_resize_from_worker_thread_and_preserves_pending_restore() {
        let gui_tid = std::thread::current().id();
        let plugin = GedkPlugin::<ResizableGridSpec>::default();
        let params = plugin.params.clone();
        let params_for_ctx = params.clone();
        let ctx = Arc::new(MockGuiContext {
            accept_resize: std::sync::atomic::AtomicBool::new(true),
            resize_calls: AtomicU32::new(0),
            last_seen_size: Mutex::new(None),
            call_threads: Mutex::new(Vec::new()),
            size_reader: Box::new(move || params_for_ctx.editor_size()),
        });
        let init_size = params.editor_size();
        let backend = Arc::new(Mutex::new(NihBackend::<ResizableGridSpec> {
            params: params.clone(),
            context: ctx.clone(),
            gui_thread_id: gui_tid,
            pending: vec![None; ResizableGridSpec::PARAMS.len()],
            in_gesture: vec![false; ResizableGridSpec::PARAMS.len()],
            seen_restored_rev: params.editor_size_restored_rev(),
            current_live_size: Arc::new(AtomicU64::new(pack_editor_size(init_size.0, init_size.1))),
            gui_wakeup_needed: false,
        }));

        // 1. Worker thread calling request_resize must NEVER invoke host GuiContext::request_resize,
        //    HostResizeRequester, or gui_callback_trigger while `backend` is held; it queues the
        //    resize and flags `take_gui_wakeup_needed` for firing AFTER unlocking `backend`.
        let trigger_calls = Arc::new(AtomicU32::new(0));
        let trigger_clone = trigger_calls.clone();
        params.set_gui_callback_trigger(Some(Arc::new(move || {
            trigger_clone.fetch_add(1, Ordering::Relaxed);
        })));
        let requester_calls = Arc::new(AtomicU32::new(0));
        let req_calls_clone = requester_calls.clone();
        params.set_host_resize_requester(
            1,
            Arc::new(move |_w, _h| {
                req_calls_clone.fetch_add(1, Ordering::Relaxed);
                true
            }),
        );
        let backend_w = backend.clone();
        let worker_res = std::thread::spawn(move || {
            let mut b = backend_w.lock().unwrap();
            let r = b.request_resize(900, 540);
            assert!(b.take_gui_wakeup_needed());
            assert!(b.gui_wakeup_trigger().is_some());
            r
        })
        .join()
        .unwrap();
        assert_eq!(worker_res, None);
        assert_eq!(ctx.resize_calls.load(Ordering::Relaxed), 0);
        assert_eq!(requester_calls.load(Ordering::Relaxed), 0);
        assert_eq!(trigger_calls.load(Ordering::Relaxed), 0);
        assert_eq!(params.editor_size(), (640, 420));

        // Clear custom requester to exercise GuiContext path on both worker and GUI thread.
        params.clear_host_resize_requester(1);

        // Draining on the GUI thread processes the queued drag resize (900x540) on gui_tid.
        assert_eq!(
            backend.lock().unwrap().drain_pending_gui_resizes(),
            Some((900, 540))
        );
        assert_eq!(ctx.resize_calls.load(Ordering::Relaxed), 1);
        assert_eq!(ctx.call_threads.lock().unwrap().as_slice(), &[gui_tid]);
        assert_eq!(params.editor_size(), (900, 540));

        // 2. Worker thread observing a restored state must NEVER invoke host resize or trigger
        //    while locked; it sets `take_gui_wakeup_needed` and keeps the restore queued.
        let mut restored = std::collections::BTreeMap::new();
        restored.insert(
            crate::params::EDITOR_SIZE_KEY.to_string(),
            "880x520".to_string(),
        );
        params.deserialize_fields(&restored);

        let backend_w = backend.clone();
        let worker_restore = std::thread::spawn(move || {
            let mut b = backend_w.lock().unwrap();
            let r = b.take_restored_size();
            assert!(b.take_gui_wakeup_needed());
            r
        })
        .join()
        .unwrap();
        assert_eq!(worker_restore, None);
        assert_eq!(ctx.resize_calls.load(Ordering::Relaxed), 1);
        assert_eq!(trigger_calls.load(Ordering::Relaxed), 0);

        // 3. Subsequent GUI-thread drain picks up the queued restored size and negotiates it on gui_tid.
        assert_eq!(
            backend.lock().unwrap().drain_pending_gui_resizes(),
            Some((880, 520))
        );
        assert_eq!(ctx.resize_calls.load(Ordering::Relaxed), 2);
        assert_eq!(
            ctx.call_threads.lock().unwrap().as_slice(),
            &[gui_tid, gui_tid]
        );
        assert_eq!(params.editor_size(), (880, 520));

        // 4. With disallow_nih_resize_fallback set (wrapped VST3 instance) and no active
        //    outer requester, request_resize must NOT fall back to GuiContext::request_resize().
        params.set_disallow_nih_resize_fallback(true);
        assert_eq!(backend.lock().unwrap().request_resize(940, 580), None);
        assert_eq!(ctx.resize_calls.load(Ordering::Relaxed), 2);
        assert_eq!(params.editor_size(), (880, 520));
    }
}
