//! Integration tests for `gedk-fx-plugin-runtime` covering 300+ parameter scaling,
//! non-racy concurrent `PanelLink` edits, MPE per-channel routing, `smooth_ms`
//! parameter smoothing, `export_dynamic_abi!`, and `standalone::smoke_test_json`.

use std::sync::Arc;
use std::sync::atomic::AtomicU64;

use gedk_fx_plugin_runtime::{
    BusLayoutSpec, Device, DisplaySpec, DynamicDevice, EffectSpec, Engine, HostStateValue,
    MidiEvent, MidiEventData, MidiIoConfig, ParamChange, ParamKind, ParamScale, ParamSpec,
    PluginFeature, ProcessContext, TransportInfo, new_link, standalone,
};

const MANY_COUNT: usize = 300;

const fn make_many_params() -> [ParamSpec; MANY_COUNT] {
    let mut out = [ParamSpec {
        number: 1,
        name: "p",
        label: "p",
        kind: ParamKind::Continuous,
        default: 0.0,
        min: 0.0,
        max: 100.0,
        step: 0.1,
        choices: &[],
        scale: ParamScale::Linear,
        hidden: false,
        unit: "",
        midi_cc: None,
        smooth_ms: 0.0,
    }; MANY_COUNT];
    let mut i = 0;
    while i < MANY_COUNT {
        out[i].number = (i + 1) as u32;
        out[i].default = 1.0;
        if i == 0 {
            // 1 ms smoothing at 4 kHz = 4 samples.
            out[i].smooth_ms = 1.0;
        }
        i += 1;
    }
    out
}

static MANY_PARAMS: [ParamSpec; MANY_COUNT] = make_many_params();

pub struct ManyParamDsp {
    params: [f64; MANY_COUNT],
    bend_by_voice: f64,
    meter0: f64,
    display: [f64; 2],
}

impl Default for ManyParamDsp {
    fn default() -> Self {
        Self::new()
    }
}

impl ManyParamDsp {
    pub const NUM_INPUTS: usize = 1;
    pub const NUM_OUTPUTS: usize = 1;
    pub const NUM_PARAMS: usize = MANY_COUNT;
    pub const NUM_METERS: usize = 1;
    pub const NUM_DISPLAY_BUFFERS: usize = 1;
    pub const IS_INSTRUMENT: bool = true;

    pub fn new() -> Self {
        Self {
            params: [1.0; MANY_COUNT],
            bend_by_voice: 0.0,
            meter0: 0.0,
            display: [0.0; 2],
        }
    }
    pub fn set_voice_seed(&mut self, _: u32) {}
    pub fn init(&mut self, _: f64) {}
    pub fn reset(&mut self) {
        self.bend_by_voice = 0.0;
    }
    pub fn set_param(&mut self, index: usize, value: f64) {
        if let Some(slot) = self.params.get_mut(index) {
            *slot = value;
        }
    }
    pub fn get_param(&self, index: usize) -> f64 {
        self.params.get(index).copied().unwrap_or(0.0)
    }
    pub fn apply_sliders(&mut self) {}
    pub fn set_transport(&mut self, _: f64, _: i32, _: f64, _: f64, _: i32, _: i32) {}
    pub fn push_midi_short(&mut self, _: u32, status: u8, d1: u8, d2: u8) {
        if (status & 0xF0) == 0xE0 {
            let raw = (u16::from(d2) << 7) | u16::from(d1);
            self.bend_by_voice = (f64::from(raw) - 8192.0) / 8192.0;
        }
    }
    pub fn push_midi_sysex(&mut self, _: u32, _: &[u8]) {}
    pub fn drain_midi_out<F: FnMut(u32, &[u8])>(&mut self, _: F) {}

    pub fn take_midi_dropped(&mut self) -> u32 {
        0
    }
    pub fn load_resource_bytes(&mut self, _: &str, _: &[u8]) {}
    pub fn load_audio_resource(&mut self, _: &str, _: usize, _: f64, _: &[f64]) {}
    pub fn set_gmem(&mut self, _: Option<Arc<Vec<AtomicU64>>>) {}
    pub fn begin_block(&mut self, _: usize) {}
    pub fn process_sample(&mut self, inputs: &[f64], outputs: &mut [f64]) {
        let inp = inputs.first().copied().unwrap_or(0.0);
        // Output encodes param 0, param 299, and per-voice pitch bend.
        let out = inp * self.params[0] + self.params[299] + self.bend_by_voice;
        if let Some(slot) = outputs.first_mut() {
            *slot = out;
        }
        self.meter0 = self.params[299];
        self.display = [self.params[0], self.bend_by_voice];
    }
    pub fn process_block(&mut self, inputs: &[&[f64]], outputs: &mut [&mut [f64]], frames: usize) {
        let mut inp = [0.0; 1];
        let mut out = [0.0; 1];
        for i in 0..frames {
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
        if index == 0 { self.meter0 } else { 0.0 }
    }
    pub fn write_meter(&mut self, index: usize, value: f64) {
        if index == 0 {
            self.meter0 = value;
        }
    }
    pub fn display_buffer(&self, index: usize) -> &[f64] {
        if index == 0 { &self.display } else { &[] }
    }
    pub fn pdc_delay(&self) -> f64 {
        0.0
    }
    pub fn ext_tail_size(&self) -> f64 {
        0.0
    }
    pub fn serialize_save(&mut self) -> Vec<f64> {
        vec![self.params[299]]
    }
    pub fn serialize_load(&mut self, state: &[f64]) {
        if let Some(&v) = state.first() {
            self.params[299] = v;
        }
    }
}

gedk_fx_plugin_runtime::impl_native_dsp!(ManyParamDsp);

pub struct ManyParamSpec;

impl EffectSpec for ManyParamSpec {
    type Dsp = ManyParamDsp;

    const NAME: &'static str = "ManyParam300";
    const VENDOR: &'static str = "gedk";
    const VERSION: &'static str = "0.1.0";
    const DESCRIPTION: &'static str = "300-parameter integration test effect";
    const CLAP_ID: &'static str = "test.gedk.many300";
    const LV2_URI: &'static str = "urn:test:many300";
    const VST3_CLASS_ID: [u8; 16] = *b"ManyParam300Vst3";
    const FEATURES: &'static [PluginFeature] =
        &[PluginFeature::Instrument, PluginFeature::Synthesizer];
    const BUS_LAYOUTS: &'static [BusLayoutSpec] = &[BusLayoutSpec::mono()];

    const PARAMS: &'static [ParamSpec] = &MANY_PARAMS;
    const METERS: &'static [&'static str] = &["m0"];
    const DISPLAYS: &'static [DisplaySpec] = &[DisplaySpec { name: "d0", len: 2 }];
    const MIDI_INPUT: MidiIoConfig = MidiIoConfig::Full;
    const NVOICES: Option<u32> = Some(2);
    const HAS_SERIALIZE: bool = true;
}

gedk_fx_plugin_runtime::export_dynamic_abi!(ManyParamSpec);

#[test]
fn three_hundred_params_non_racy_concurrent_panel_edit_and_host_state() {
    let link = new_link::<ManyParamSpec>();
    assert_eq!(link.param_count(), 300);

    let mut engine = Engine::<ManyParamSpec>::new(link.clone());
    engine.set_max_voices(1);
    engine.prepare(4_000.0, 16);

    // Panel writes parameter 299 = 77.0; concurrent host write with stale value 2.0 must NOT win.
    assert!(link.set_param_from_panel(299, 77.0));
    engine.set_param(299, 2.0);
    assert_eq!(link.param(299), Some(77.0));

    // When the engine processes the next block, the panel edit reaches DSP cleanly.
    let inp = [0.0_f64; 4];
    let mut out = [0.0_f64; 4];
    let in_bus: [&[f64]; 1] = [&inp];
    let in_buses: [&[&[f64]]; 1] = [&in_bus];
    let mut out_bus: [&mut [f64]; 1] = [&mut out];
    let mut out_buses: [&mut [&mut [f64]]; 1] = [&mut out_bus];
    let mut midi_out = gedk_fx_plugin_runtime::MidiOutList::growing(0);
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
    assert_eq!(out, [77.0; 4]);
    assert_eq!(engine.param(299), Some(77.0));
    assert_eq!(link.meter(0), Some(77.0));

    // Host state channel carries live theme tokens alongside 300 parameters.
    link.set_colourway("warm-grey");
    link.set_host_state("track_name", HostStateValue::String("Lead".to_string()));
    assert_eq!(link.host_state().colourway.as_deref(), Some("warm-grey"));
}

#[test]
fn smooth_ms_ramps_param_across_samples() {
    let link = new_link::<ManyParamSpec>();
    let mut engine = Engine::<ManyParamSpec>::new(link);
    engine.set_max_voices(1);
    engine.prepare(4_000.0, 16);
    engine.set_param(299, 0.0);

    // Param 0 has smooth_ms = 1.0 -> 4 samples at 4 kHz: 1.0 -> 5.0 ramps [2, 3, 4, 5].
    engine.set_param_smoothed(0, 5.0);
    let inp = [1.0_f64; 4];
    let mut out = [0.0_f64; 4];
    let in_bus: [&[f64]; 1] = [&inp];
    let in_buses: [&[&[f64]]; 1] = [&in_bus];
    let mut out_bus: [&mut [f64]; 1] = [&mut out];
    let mut out_buses: [&mut [&mut [f64]]; 1] = [&mut out_bus];
    let mut midi_out = gedk_fx_plugin_runtime::MidiOutList::growing(0);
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
    assert_eq!(out, [2.0, 3.0, 4.0, 5.0]);
}

#[test]
fn mpe_per_channel_pitch_bend_routes_independently_to_each_voice() {
    let link = new_link::<ManyParamSpec>();
    let mut engine = Engine::<ManyParamSpec>::new(link);
    engine.prepare(48_000.0, 16);
    engine.set_param(0, 0.0);
    engine.set_param(299, 0.0);

    // Voice 0 on MPE member channel 2 bends +0.5; voice 1 on channel 3 bends -0.25.
    // Summed output = 0.5 + (-0.25) = +0.25.
    let midi_in = [
        MidiEvent {
            sample_offset: 0,
            data: MidiEventData::NoteOn {
                channel: 2,
                key: 60,
                velocity: 1.0,
            },
        },
        MidiEvent {
            sample_offset: 0,
            data: MidiEventData::NoteOn {
                channel: 3,
                key: 64,
                velocity: 1.0,
            },
        },
        MidiEvent {
            sample_offset: 0,
            data: MidiEventData::PitchBend {
                channel: 2,
                value: 0.5,
            },
        },
        MidiEvent {
            sample_offset: 0,
            data: MidiEventData::PitchBend {
                channel: 3,
                value: -0.25,
            },
        },
    ];
    let inp = [0.0_f64; 2];
    let mut out = [0.0_f64; 2];
    let in_bus: [&[f64]; 1] = [&inp];
    let in_buses: [&[&[f64]]; 1] = [&in_bus];
    let mut out_bus: [&mut [f64]; 1] = [&mut out];
    let mut out_buses: [&mut [&mut [f64]]; 1] = [&mut out_bus];
    let mut midi_out = gedk_fx_plugin_runtime::MidiOutList::growing(0);
    let mut ctx = ProcessContext {
        input_buses: &in_buses,
        output_buses: &mut out_buses,
        frames: 2,
        transport: TransportInfo::default(),
        midi_in: &midi_in,
        midi_out: &mut midi_out,
        param_changes: &[],
    };
    engine.process_buses(&mut ctx);
    assert!(
        (out[0] - 0.25).abs() < 1e-3,
        "expected ~0.25, got {}",
        out[0]
    );
}

#[test]
fn export_dynamic_abi_macro_round_trips_through_box_dyn_device() {
    let entry_ptr = __gedk_fx_dynamic_abi::gedk_fx_device_entry_v1();
    let mut dev: Box<dyn Device> =
        Box::new(unsafe { DynamicDevice::from_entry_ptr(entry_ptr) }.expect("from_entry_ptr"));
    assert_eq!(dev.spec().name, "ManyParam300");
    assert_eq!(dev.spec().params.len(), 300);

    dev.set_max_voices(1);
    dev.prepare(48_000.0, 8);
    dev.set_param(0, 2.0);
    dev.schedule_param(ParamChange::step(2, 299, 10.0));

    let inp = [1.0_f64; 4];
    let mut out = [0.0_f64; 4];
    let in_bus: [&[f64]; 1] = [&inp];
    let in_buses: [&[&[f64]]; 1] = [&in_bus];
    let mut out_bus: [&mut [f64]; 1] = [&mut out];
    let mut out_buses: [&mut [&mut [f64]]; 1] = [&mut out_bus];
    let mut midi_out = gedk_fx_plugin_runtime::MidiOutList::growing(0);
    let mut ctx = ProcessContext {
        input_buses: &in_buses,
        output_buses: &mut out_buses,
        frames: 4,
        transport: TransportInfo::default(),
        midi_in: &[],
        midi_out: &mut midi_out,
        param_changes: &[],
    };
    dev.process_buses(&mut ctx);
    assert_eq!(out, [3.0, 3.0, 12.0, 12.0]);

    let json = standalone::smoke_test_json::<ManyParamSpec>(48_000.0);
    assert!(json.contains("\"name\":\"ManyParam300\""));
}

#[cfg(feature = "inspector")]
#[test]
fn steady_state_audio_process_makes_zero_heap_allocations() {
    let link = new_link::<ManyParamSpec>();
    let mut engine = Engine::<ManyParamSpec>::new(link);
    engine.prepare(48_000.0, 32);

    let inp = [0.25_f64; 32];
    let mut out = [0.0_f64; 32];
    let in_bus: [&[f64]; 1] = [&inp];
    let in_buses: [&[&[f64]]; 1] = [&in_bus];
    let mut out_bus: [&mut [f64]; 1] = [&mut out];
    let mut out_buses: [&mut [&mut [f64]]; 1] = [&mut out_bus];
    let mut midi_out = gedk_fx_plugin_runtime::MidiOutList::with_capacity(16);

    // Warm up one block, then measure allocations during steady-state audio.
    let mut ctx = ProcessContext {
        input_buses: &in_buses,
        output_buses: &mut out_buses,
        frames: 32,
        transport: TransportInfo::default(),
        midi_in: &[],
        midi_out: &mut midi_out,
        param_changes: &[],
    };
    engine.process_buses(&mut ctx);

    let scope = gedk_fx_plugin_runtime::inspector::AudioScope::enter();
    engine.process_buses(&mut ctx);
    assert_eq!(scope.thread_allocs(), 0);
}
