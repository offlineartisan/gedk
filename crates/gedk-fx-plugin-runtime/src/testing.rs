//! Test-only fake native DSPs and effect specs.

use std::sync::Arc;
use std::sync::atomic::AtomicU64;

use crate::spec::{
    AudioBusSpec, BusLayoutSpec, DisplaySpec, EffectSpec, MidiIoConfig, NativeDsp, ParamKind,
    ParamScale, ParamSpec, PluginFeature,
};

pub const SPEC_PARAMS: &[ParamSpec] = &[
    ParamSpec {
        number: 1,
        name: "amount",
        label: "amount",
        kind: ParamKind::Continuous,
        default: 2.0,
        min: 0.0,
        max: 10.0,
        step: 0.1,
        choices: &[],
        scale: ParamScale::Linear,
        hidden: false,
        unit: "",
        midi_cc: None,
        smooth_ms: 0.0,
    },
    ParamSpec {
        number: 2,
        name: "mix",
        label: "mix",
        kind: ParamKind::Continuous,
        default: 0.5,
        min: 0.0,
        max: 1.0,
        step: 0.01,
        choices: &[],
        scale: ParamScale::Linear,
        hidden: false,
        unit: "%",
        midi_cc: Some(74),
        smooth_ms: 0.0,
    },
];

/// Generated-style inherent `Dsp` struct wrapped via `impl_native_dsp!`.
pub struct FakeNativeDsp {
    params: [f64; 2],
    samples: u64,
    level: f64,
    voice_seed: u32,
    freq: f64,
    gain: f64,
    gate: f64,
    bend: f64,
    pressure: f64,
    display: [f64; 5],
    pdc: f64,
    tail: f64,
    gmem: Option<Arc<Vec<AtomicU64>>>,
    resources_loaded: usize,
    pending_midi: Vec<(u32, [u8; 3])>,
}

impl FakeNativeDsp {
    pub const NUM_INPUTS: usize = 1;
    pub const NUM_OUTPUTS: usize = 1;
    pub const NUM_PARAMS: usize = 2;
    pub const NUM_METERS: usize = 1;
    pub const NUM_DISPLAY_BUFFERS: usize = 1;
    pub const IS_INSTRUMENT: bool = false;

    pub fn new() -> Self {
        Self {
            params: [2.0, 0.5],
            samples: 0,
            level: 0.0,
            voice_seed: 0,
            freq: 0.0,
            gain: 0.0,
            gate: 0.0,
            bend: 0.0,
            pressure: 0.0,
            display: [0.0; 5],
            pdc: 0.0,
            tail: 0.0,
            gmem: None,
            resources_loaded: 0,
            pending_midi: Vec::new(),
        }
    }

    pub fn set_voice_seed(&mut self, voice_index: u32) {
        self.voice_seed = voice_index;
    }

    pub fn init(&mut self, _sample_rate: f64) {
        self.samples = 0;
        self.level = 0.0;
        self.gate = 0.0;
        self.gain = 0.0;
        self.apply_sliders();
    }

    pub fn reset(&mut self) {
        self.samples = 0;
        self.level = 0.0;
        self.gate = 0.0;
        self.gain = 0.0;
        self.pending_midi.clear();
        self.apply_sliders();
    }

    pub fn set_param(&mut self, index: usize, value: f64) {
        if let Some(p) = self.params.get_mut(index) {
            *p = value;
        }
    }

    pub fn get_param(&self, index: usize) -> f64 {
        self.params.get(index).copied().unwrap_or(0.0)
    }

    pub fn apply_sliders(&mut self) {
        // Dynamically tie latency and tail to param 1 (`mix`) when > 0.5.
        if self.params[1] > 0.5 {
            self.pdc = (self.params[1] * 100.0).round();
            self.tail = (self.params[1] * 1000.0).round();
        } else {
            self.pdc = 0.0;
            self.tail = 0.0;
        }
    }

    pub fn set_transport(
        &mut self,
        _tempo: f64,
        _play_state: i32,
        _play_position: f64,
        _beat_position: f64,
        _ts_num: i32,
        _ts_denom: i32,
    ) {
    }

    pub fn push_midi_short(&mut self, offset: u32, status: u8, data1: u8, data2: u8) {
        self.pending_midi.push((offset, [status, data1, data2]));
    }

    pub fn push_midi_sysex(&mut self, _offset: u32, _bytes: &[u8]) {}

    pub fn drain_midi_out<F: FnMut(u32, &[u8])>(&mut self, mut _f: F) {}

    pub fn take_midi_dropped(&mut self) -> u32 {
        0
    }

    pub fn load_resource_bytes(&mut self, _handle_or_name: &str, _data: &[u8]) {
        self.resources_loaded += 1;
    }

    pub fn load_audio_resource(
        &mut self,
        _handle_or_name: &str,
        _channels: usize,
        _sample_rate: f64,
        _interleaved: &[f64],
    ) {
        self.resources_loaded += 1;
    }

    pub fn set_gmem(&mut self, gmem: Option<Arc<Vec<AtomicU64>>>) {
        self.gmem = gmem;
    }

    pub fn begin_block(&mut self, _samplesblock: usize) {
        self.apply_sliders();
        for (_, [status, d1, d2]) in self.pending_midi.drain(..) {
            match status & 0xF0 {
                0x90 if d2 > 0 => {
                    self.freq = 440.0 * 2.0_f64.powf((f64::from(d1) - 69.0) / 12.0);
                    self.gain = f64::from(d2) / 127.0;
                    self.gate = 1.0;
                }
                0x90 | 0x80 => {
                    self.gate = 0.0;
                }
                0xD0 => {
                    self.pressure = f64::from(d1) / 127.0;
                }
                0xE0 => {
                    let raw = (u16::from(d2) << 7) | u16::from(d1);
                    self.bend = (f64::from(raw) - 8192.0) / 8192.0;
                }
                _ => {}
            }
        }
    }

    pub fn process_sample(&mut self, inputs: &[f64], outputs: &mut [f64]) {
        let inp = inputs.first().copied().unwrap_or(0.0);
        let out = inp * self.params[0] + self.gate * self.gain;
        if let Some(slot) = outputs.first_mut() {
            *slot = out;
        }
        self.samples += 1;
        self.level = out;
        self.display = [
            self.freq,
            self.gain,
            self.gate,
            self.samples as f64,
            f64::from(self.voice_seed),
        ];
    }

    pub fn process_block(
        &mut self,
        inputs: &[&[f64]],
        outputs: &mut [&mut [f64]],
        num_frames: usize,
    ) {
        self.begin_block(num_frames);
        let mut inp = [0.0; 1];
        let mut out = [0.0; 1];
        for i in 0..num_frames {
            inp[0] = inputs
                .first()
                .and_then(|c| c.get(i))
                .copied()
                .unwrap_or(0.0);
            self.process_sample(&inp, &mut out);
            if let Some(ch) = outputs.first_mut() {
                ch[i] = out[0];
            }
        }
    }

    pub fn read_meter(&self, index: usize) -> f64 {
        if index == 0 { self.level } else { 0.0 }
    }

    pub fn write_meter(&mut self, index: usize, value: f64) {
        if index == 0 {
            self.level = value;
        }
    }

    pub fn display_buffer(&self, index: usize) -> &[f64] {
        if index == 0 { &self.display } else { &[] }
    }

    pub fn pdc_delay(&self) -> f64 {
        self.pdc
    }

    pub fn ext_tail_size(&self) -> f64 {
        self.tail
    }

    pub fn serialize_save(&mut self) -> Vec<f64> {
        vec![self.samples as f64]
    }

    pub fn serialize_load(&mut self, state: &[f64]) {
        if let Some(&s) = state.first() {
            self.samples = s.max(0.0) as u64;
        }
    }
}

crate::impl_native_dsp!(FakeNativeDsp);

/// Stereo main + stereo sidechain DSP: `out[c] = main[c] * sidechain[c]`.
pub struct SidechainDsp;

impl NativeDsp for SidechainDsp {
    const NUM_INPUTS: usize = 4;
    const NUM_OUTPUTS: usize = 2;
    const NUM_PARAMS: usize = 0;
    const NUM_METERS: usize = 0;
    const NUM_DISPLAY_BUFFERS: usize = 0;
    const IS_INSTRUMENT: bool = false;

    fn new() -> Self {
        Self
    }
    fn set_voice_seed(&mut self, _voice_index: u32) {}
    fn init(&mut self, _sample_rate: f64) {}
    fn reset(&mut self) {}
    fn set_param(&mut self, _index: usize, _value: f64) {}
    fn get_param(&self, _index: usize) -> f64 {
        0.0
    }
    fn apply_sliders(&mut self) {}
    fn set_transport(&mut self, _: f64, _: i32, _: f64, _: f64, _: i32, _: i32) {}
    fn push_midi_short(&mut self, _: u32, _: u8, _: u8, _: u8) {}
    fn push_midi_sysex(&mut self, _: u32, _: &[u8]) {}
    fn drain_midi_out(&mut self, _: &mut dyn FnMut(u32, &[u8])) {}
    fn load_resource_bytes(&mut self, _: &str, _: &[u8]) {}
    fn load_audio_resource(&mut self, _: &str, _: usize, _: f64, _: &[f64]) {}
    fn set_gmem(&mut self, _: Option<Arc<Vec<AtomicU64>>>) {}
    fn begin_block(&mut self, _: usize) {}
    fn process_sample(&mut self, inputs: &[f64], outputs: &mut [f64]) {
        let ml = inputs.first().copied().unwrap_or(0.0);
        let mr = inputs.get(1).copied().unwrap_or(0.0);
        let sl = inputs.get(2).copied().unwrap_or(0.0);
        let sr = inputs.get(3).copied().unwrap_or(0.0);
        if let Some(o) = outputs.first_mut() {
            *o = ml * sl;
        }
        if let Some(o) = outputs.get_mut(1) {
            *o = mr * sr;
        }
    }
    fn process_block(&mut self, inputs: &[&[f64]], outputs: &mut [&mut [f64]], num_frames: usize) {
        let mut inp = [0.0; 4];
        let mut out = [0.0; 2];
        for i in 0..num_frames {
            for (c, slot) in inp.iter_mut().enumerate() {
                *slot = inputs.get(c).and_then(|s| s.get(i)).copied().unwrap_or(0.0);
            }
            self.process_sample(&inp, &mut out);
            for (dst, &val) in outputs.iter_mut().zip(out.iter()) {
                dst[i] = val;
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

/// Zero-audio MIDI echo processor for testing sample-accurate MIDI I/O and SysEx.
pub struct MidiEchoDsp {
    out: Vec<(u32, Vec<u8>)>,
}

impl NativeDsp for MidiEchoDsp {
    const NUM_INPUTS: usize = 0;
    const NUM_OUTPUTS: usize = 0;
    const NUM_PARAMS: usize = 0;
    const NUM_METERS: usize = 0;
    const NUM_DISPLAY_BUFFERS: usize = 0;
    const IS_INSTRUMENT: bool = false;

    fn new() -> Self {
        Self { out: Vec::new() }
    }
    fn set_voice_seed(&mut self, _: u32) {}
    fn init(&mut self, _: f64) {}
    fn reset(&mut self) {
        self.out.clear();
    }
    fn set_param(&mut self, _: usize, _: f64) {}
    fn get_param(&self, _: usize) -> f64 {
        0.0
    }
    fn apply_sliders(&mut self) {}
    fn set_transport(&mut self, _: f64, _: i32, _: f64, _: f64, _: i32, _: i32) {}
    fn push_midi_short(&mut self, offset: u32, status: u8, data1: u8, data2: u8) {
        self.out.push((offset, vec![status, data1, data2]));
    }
    fn push_midi_sysex(&mut self, offset: u32, bytes: &[u8]) {
        self.out.push((offset, bytes.to_vec()));
    }
    fn drain_midi_out(&mut self, f: &mut dyn FnMut(u32, &[u8])) {
        for (off, bytes) in self.out.drain(..) {
            f(off, &bytes);
        }
    }
    fn load_resource_bytes(&mut self, _: &str, _: &[u8]) {}
    fn load_audio_resource(&mut self, _: &str, _: usize, _: f64, _: &[f64]) {}
    fn set_gmem(&mut self, _: Option<Arc<Vec<AtomicU64>>>) {}
    fn begin_block(&mut self, _: usize) {}
    fn process_sample(&mut self, _: &[f64], _: &mut [f64]) {}
    fn process_block(&mut self, _: &[&[f64]], _: &mut [&mut [f64]], _: usize) {}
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

pub struct MonoSpec;

impl EffectSpec for MonoSpec {
    type Dsp = FakeNativeDsp;

    const NAME: &'static str = "Fake Mono";
    const VENDOR: &'static str = "gedk";
    const VERSION: &'static str = "0.1.0";
    const DESCRIPTION: &'static str = "Mono test fixture";
    const CLAP_ID: &'static str = "test.fake.mono";
    const LV2_URI: &'static str = "urn:test:fake-mono";
    const VST3_CLASS_ID: [u8; 16] = *b"FakeMonoTestVst3";
    const FEATURES: &'static [PluginFeature] = &[PluginFeature::AudioEffect, PluginFeature::Mono];
    const BUS_LAYOUTS: &'static [BusLayoutSpec] = &[BusLayoutSpec::mono()];

    const PARAMS: &'static [ParamSpec] = SPEC_PARAMS;
    const METERS: &'static [&'static str] = &["level"];
    const METER_NAMES: &'static [&'static str] = &["level"];
    const DISPLAYS: &'static [DisplaySpec] = &[DisplaySpec {
        name: "scope",
        len: 5,
    }];
    const RESOURCES: &'static [&'static str] = &["table.bin", "kick.wav"];

    const MIDI_INPUT: MidiIoConfig = MidiIoConfig::Full;
    const UI_SIZE: Option<(u32, u32)> = Some((100, 50));
    const UI_SIZES: Option<gedk_fx_spec::PanelSizes> = Some(gedk_fx_spec::PanelSizes {
        sm: (96, 168),
        md: (100, 50),
        lg: (960, 600),
    });
}

pub struct PolySpec;

impl EffectSpec for PolySpec {
    type Dsp = FakeNativeDsp;

    const NAME: &'static str = "Fake Poly";
    const VENDOR: &'static str = "gedk";
    const VERSION: &'static str = "0.1.0";
    const DESCRIPTION: &'static str = "Poly test fixture";
    const CLAP_ID: &'static str = "test.fake.poly";
    const LV2_URI: &'static str = "urn:test:fake-poly";
    const VST3_CLASS_ID: [u8; 16] = *b"FakePolyTestVst3";
    const FEATURES: &'static [PluginFeature] =
        &[PluginFeature::Instrument, PluginFeature::Synthesizer];
    const BUS_LAYOUTS: &'static [BusLayoutSpec] = &[BusLayoutSpec::mono()];

    const PARAMS: &'static [ParamSpec] = SPEC_PARAMS;
    const METERS: &'static [&'static str] = &["level"];
    const DISPLAYS: &'static [DisplaySpec] = &[DisplaySpec {
        name: "scope",
        len: 5,
    }];

    const LATENCY: u32 = 32;
    const MIDI_INPUT: MidiIoConfig = MidiIoConfig::Full;
    const NVOICES: Option<u32> = Some(4);
}

pub struct StatefulSpec;

impl EffectSpec for StatefulSpec {
    type Dsp = FakeNativeDsp;

    const NAME: &'static str = "Fake Stateful";
    const VENDOR: &'static str = "gedk";
    const VERSION: &'static str = "0.1.0";
    const DESCRIPTION: &'static str = "Stateful test fixture";
    const CLAP_ID: &'static str = "test.fake.stateful";
    const LV2_URI: &'static str = "urn:test:fake-stateful";
    const VST3_CLASS_ID: [u8; 16] = *b"FakeStateTestVst";
    const BUS_LAYOUTS: &'static [BusLayoutSpec] = &[BusLayoutSpec::mono()];

    const PARAMS: &'static [ParamSpec] = SPEC_PARAMS;
    const METERS: &'static [&'static str] = &["level"];
    const DISPLAYS: &'static [DisplaySpec] = &[DisplaySpec {
        name: "scope",
        len: 5,
    }];

    const HAS_SERIALIZE: bool = true;
}

pub struct SidechainSpec;

const SIDECHAIN_BUSES: &[AudioBusSpec] = &[AudioBusSpec {
    name: "Sidechain",
    channels: 2,
    is_main: false,
    optional: true,
}];

impl EffectSpec for SidechainSpec {
    type Dsp = SidechainDsp;

    const NAME: &'static str = "Fake Sidechain";
    const VENDOR: &'static str = "gedk";
    const VERSION: &'static str = "0.1.0";
    const DESCRIPTION: &'static str = "Sidechain test fixture";
    const CLAP_ID: &'static str = "test.fake.sidechain";
    const LV2_URI: &'static str = "urn:test:fake-sidechain";
    const VST3_CLASS_ID: [u8; 16] = *b"FakeSideTestVst3";
    const BUS_LAYOUTS: &'static [BusLayoutSpec] = &[BusLayoutSpec {
        main_input_channels: 2,
        main_output_channels: 2,
        aux_inputs: SIDECHAIN_BUSES,
        aux_outputs: &[],
    }];

    const PARAMS: &'static [ParamSpec] = &[];
}

pub struct MidiEchoSpec;

impl EffectSpec for MidiEchoSpec {
    type Dsp = MidiEchoDsp;

    const NAME: &'static str = "Fake MIDI Echo";
    const VENDOR: &'static str = "gedk";
    const VERSION: &'static str = "0.1.0";
    const DESCRIPTION: &'static str = "MIDI effect fixture";
    const CLAP_ID: &'static str = "test.fake.midiecho";
    const LV2_URI: &'static str = "urn:test:fake-midiecho";
    const VST3_CLASS_ID: [u8; 16] = *b"FakeMidiTestVst3";
    const FEATURES: &'static [PluginFeature] = &[PluginFeature::NoteEffect];
    const BUS_LAYOUTS: &'static [BusLayoutSpec] = &[BusLayoutSpec {
        main_input_channels: 0,
        main_output_channels: 0,
        aux_inputs: &[],
        aux_outputs: &[],
    }];

    const PARAMS: &'static [ParamSpec] = &[];
    const MIDI_INPUT: MidiIoConfig = MidiIoConfig::Full;
    const MIDI_OUTPUT: MidiIoConfig = MidiIoConfig::Full;
}
