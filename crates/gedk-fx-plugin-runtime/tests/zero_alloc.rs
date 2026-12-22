//! Audio-thread zero-allocation verification for `Engine` and `DynamicDevice`.

use std::sync::Arc;
use std::sync::atomic::AtomicU64;

use gedk_fx_plugin_runtime::abi::{GedkDeviceEntryV1, entry_v1, format_effect_descriptor_json};
use gedk_fx_plugin_runtime::{
    AudioBusSpec, BusLayoutSpec, Device, DynamicDevice, EffectSpec, Engine, MidiEvent,
    MidiEventData, MidiIoConfig, MidiOutList, NativeDsp, ParamChange, ParamKind, ParamScale,
    ParamSpec, PluginFeature, ProcessContext, TransportInfo, new_link,
};

#[path = "common/alloc_tracker.rs"]
mod alloc_tracker;

use alloc_tracker::AllocScope;

struct ZeroAllocMidiGainDsp {
    gain: f64,
    out_midi: [(u32, [u8; 3]); 16],
    out_len: usize,
}

impl NativeDsp for ZeroAllocMidiGainDsp {
    const NUM_INPUTS: usize = 2;
    const NUM_OUTPUTS: usize = 2;
    const NUM_PARAMS: usize = 1;
    const NUM_METERS: usize = 1;
    const NUM_DISPLAY_BUFFERS: usize = 0;
    const IS_INSTRUMENT: bool = false;

    fn new() -> Self {
        Self {
            gain: 1.0,
            out_midi: [(0, [0; 3]); 16],
            out_len: 0,
        }
    }
    fn set_voice_seed(&mut self, _: u32) {}
    fn init(&mut self, _: f64) {}
    fn reset(&mut self) {
        self.out_len = 0;
    }
    fn set_param(&mut self, index: usize, value: f64) {
        if index == 0 {
            self.gain = value;
        }
    }
    fn get_param(&self, index: usize) -> f64 {
        if index == 0 { self.gain } else { 0.0 }
    }
    fn apply_sliders(&mut self) {}
    fn set_transport(&mut self, _: f64, _: i32, _: f64, _: f64, _: i32, _: i32) {}
    fn push_midi_short(&mut self, offset: u32, status: u8, data1: u8, data2: u8) {
        if self.out_len < self.out_midi.len() {
            self.out_midi[self.out_len] = (offset, [status, data1, data2]);
            self.out_len += 1;
        }
    }
    fn push_midi_sysex(&mut self, _: u32, _: &[u8]) {}
    fn drain_midi_out(&mut self, f: &mut dyn FnMut(u32, &[u8])) {
        for i in 0..self.out_len {
            let (off, msg) = self.out_midi[i];
            f(off, &msg);
        }
        self.out_len = 0;
    }
    fn load_resource_bytes(&mut self, _: &str, _: &[u8]) {}
    fn load_audio_resource(&mut self, _: &str, _: usize, _: f64, _: &[f64]) {}
    fn set_gmem(&mut self, _: Option<Arc<Vec<AtomicU64>>>) {}
    fn begin_block(&mut self, _: usize) {}
    fn process_sample(&mut self, inputs: &[f64], outputs: &mut [f64]) {
        for (dst, &src) in outputs.iter_mut().zip(inputs.iter()) {
            *dst = src * self.gain;
        }
    }
    fn process_block(&mut self, inputs: &[&[f64]], outputs: &mut [&mut [f64]], frames: usize) {
        for i in 0..frames {
            for c in 0..outputs.len().min(inputs.len()) {
                outputs[c][i] = inputs[c][i] * self.gain;
            }
        }
    }
    fn read_meter(&self, _: usize) -> f64 {
        self.gain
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

struct ZeroAllocSpec;

impl EffectSpec for ZeroAllocSpec {
    type Dsp = ZeroAllocMidiGainDsp;
    const NAME: &'static str = "ZeroAlloc";
    const VENDOR: &'static str = "gedk";
    const VERSION: &'static str = "0.1.0";
    const DESCRIPTION: &'static str = "Zero-allocation audio test";
    const CLAP_ID: &'static str = "test.zero.alloc";
    const LV2_URI: &'static str = "urn:test:zero-alloc";
    const VST3_CLASS_ID: [u8; 16] = *b"ZeroAllocTestV01";
    const FEATURES: &'static [PluginFeature] = &[PluginFeature::AudioEffect];
    const BUS_LAYOUTS: &'static [BusLayoutSpec] = &[BusLayoutSpec::stereo()];
    const PARAMS: &'static [ParamSpec] = &[ParamSpec {
        number: 1,
        name: "Gain",
        label: "Gain",
        kind: ParamKind::Continuous,
        default: 1.0,
        min: 0.0,
        max: 4.0,
        step: 0.01,
        choices: &[],
        scale: ParamScale::Linear,
        hidden: false,
        unit: "",
        midi_cc: None,
        smooth_ms: 0.0,
    }];
    const METERS: &'static [&'static str] = &["gain"];
    const MIDI_INPUT: MidiIoConfig = MidiIoConfig::Full;
    const MIDI_OUTPUT: MidiIoConfig = MidiIoConfig::Full;
}

fn zero_alloc_entry() -> &'static GedkDeviceEntryV1 {
    unsafe extern "C" fn desc(out_len: *mut usize) -> *const u8 {
        let json = Box::leak(format_effect_descriptor_json::<ZeroAllocSpec>().into_boxed_str());
        if !out_len.is_null() {
            unsafe { *out_len = json.len() };
        }
        json.as_ptr()
    }
    Box::leak(Box::new(entry_v1::<ZeroAllocSpec>(desc)))
}

#[test]
fn alloc_scope_counts_known_allocations_and_isolates_concurrent_threads() {
    use std::sync::atomic::{AtomicBool, Ordering};

    // Known-allocation control on the current thread.
    let scope = AllocScope::enter();
    let payload: Vec<u8> = std::hint::black_box(vec![1u8; 256]);
    let observed = scope.count();
    drop(scope);
    assert_eq!(payload.len(), 256);
    assert!(
        observed > 0,
        "known heap allocation inside AllocScope must register a nonzero count"
    );

    // Concurrent thread allocations must neither leak into nor clear the count on another thread.
    let main_entered = Arc::new(AtomicBool::new(false));
    let worker_done = Arc::new(AtomicBool::new(false));
    let worker = {
        let main_entered = main_entered.clone();
        let worker_done = worker_done.clone();
        std::thread::spawn(move || {
            while !main_entered.load(Ordering::Acquire) {
                std::hint::spin_loop();
            }
            let scope = AllocScope::enter();
            let mut bufs = Vec::new();
            for _ in 0..8 {
                bufs.push(std::hint::black_box(vec![7u8; 128]));
            }
            let count = scope.count();
            drop(scope);
            worker_done.store(true, Ordering::Release);
            std::hint::black_box(bufs);
            count
        })
    };

    let scope = AllocScope::enter();
    main_entered.store(true, Ordering::Release);
    while !worker_done.load(Ordering::Acquire) {
        std::hint::spin_loop();
    }
    let main_count = scope.count();
    drop(scope);
    let worker_count = worker.join().unwrap();

    assert_eq!(
        main_count, 0,
        "allocations on a concurrent thread must not bleed into another thread's AllocScope"
    );
    assert!(
        worker_count > 0,
        "concurrent worker's own AllocScope must retain its nonzero count"
    );
}

#[test]
fn engine_process_buses_with_scheduled_params_and_midi_out_allocates_zero_bytes() {
    let mut engine = Engine::<ZeroAllocSpec>::new(new_link::<ZeroAllocSpec>());
    engine.prepare(48_000.0, 32);

    let in_l = [0.5_f64; 32];
    let in_r = [-0.5_f64; 32];
    let mut out_l = [0.0_f64; 32];
    let mut out_r = [0.0_f64; 32];
    let in_bus: [&[f64]; 2] = [&in_l, &in_r];
    let in_buses: [&[&[f64]]; 1] = [&in_bus];
    let mut midi_out = MidiOutList::with_capacity(64);
    let midi_in = [
        MidiEvent {
            sample_offset: 2,
            data: MidiEventData::NoteOn {
                channel: 0,
                key: 60,
                velocity: 0.8,
            },
        },
        MidiEvent {
            sample_offset: 10,
            data: MidiEventData::NoteOff {
                channel: 0,
                key: 60,
                velocity: 0.0,
            },
        },
    ];
    let changes = [ParamChange::linear(4, 0, 2.0, 12)];

    // Schedule changes spanning current and next block to exercise `scheduled_params` retention.
    engine.schedule_param(ParamChange::step(8, 0, 1.5));
    engine.schedule_param(ParamChange::step(40, 0, 2.5));

    {
        let scope = AllocScope::enter();
        for _ in 0..4 {
            midi_out.clear();
            let mut out_bus: [&mut [f64]; 2] = [&mut out_l, &mut out_r];
            let mut out_buses: [&mut [&mut [f64]]; 1] = [&mut out_bus];
            let mut ctx = ProcessContext {
                input_buses: &in_buses,
                output_buses: &mut out_buses,
                frames: 32,
                transport: TransportInfo::default(),
                midi_in: &midi_in,
                midi_out: &mut midi_out,
                param_changes: &changes,
            };
            engine.process_buses(&mut ctx);
            assert_eq!(midi_out.len(), 2);
            assert_eq!(midi_out[0].sample_offset, 2);
            assert_eq!(midi_out[1].sample_offset, 10);
        }
        assert_eq!(
            scope.count(),
            0,
            "Engine::process_buses allocated on the audio thread"
        );
    }
}

#[test]
fn dynamic_device_f64_and_f32_process_buses_allocate_zero_bytes() {
    let mut dev = DynamicDevice::from_entry(zero_alloc_entry()).expect("create DynamicDevice");
    dev.prepare(48_000.0, 32);

    let in_l = [0.25_f64; 32];
    let in_r = [0.5_f64; 32];
    let mut out_l = [0.0_f64; 32];
    let mut out_r = [0.0_f64; 32];
    let in_bus: [&[f64]; 2] = [&in_l, &in_r];
    let in_buses: [&[&[f64]]; 1] = [&in_bus];

    let in_l32 = [0.25_f32; 32];
    let in_r32 = [0.5_f32; 32];
    let mut out_l32 = [0.0_f32; 32];
    let mut out_r32 = [0.0_f32; 32];
    let in_bus32: [&[f32]; 2] = [&in_l32, &in_r32];
    let in_buses32: [&[&[f32]]; 1] = [&in_bus32];

    let mut midi_out = MidiOutList::with_capacity(64);
    let midi_in = [MidiEvent {
        sample_offset: 6,
        data: MidiEventData::NoteOn {
            channel: 1,
            key: 64,
            velocity: 1.0,
        },
    }];
    let changes = [ParamChange::step(0, 0, 2.0)];

    {
        let scope = AllocScope::enter();
        for _ in 0..4 {
            midi_out.clear();
            let mut out_bus: [&mut [f64]; 2] = [&mut out_l, &mut out_r];
            let mut out_buses: [&mut [&mut [f64]]; 1] = [&mut out_bus];
            let mut ctx = ProcessContext {
                input_buses: &in_buses,
                output_buses: &mut out_buses,
                frames: 32,
                transport: TransportInfo::default(),
                midi_in: &midi_in,
                midi_out: &mut midi_out,
                param_changes: &changes,
            };
            dev.process_buses(&mut ctx);
            assert_eq!(out_l[0], 0.5);
            assert_eq!(midi_out.len(), 1);
            assert_eq!(midi_out[0].sample_offset, 6);

            midi_out.clear();
            let mut out_bus32: [&mut [f32]; 2] = [&mut out_l32, &mut out_r32];
            let mut out_buses32: [&mut [&mut [f32]]; 1] = [&mut out_bus32];
            dev.process_buses_f32(
                &in_buses32,
                &mut out_buses32,
                32,
                TransportInfo::default(),
                &midi_in,
                &mut midi_out,
                &changes,
            );
            assert_eq!(out_l32[0], 0.5);
            assert_eq!(midi_out.len(), 1);
        }
        assert_eq!(
            scope.count(),
            0,
            "DynamicDevice::process_buses / process_buses_f32 allocated on the audio thread"
        );
    }
}

struct MultiLayoutSidechainDsp;

impl NativeDsp for MultiLayoutSidechainDsp {
    const NUM_INPUTS: usize = 4;
    const NUM_OUTPUTS: usize = 2;
    const NUM_PARAMS: usize = 0;
    const NUM_METERS: usize = 0;
    const NUM_DISPLAY_BUFFERS: usize = 0;
    const IS_INSTRUMENT: bool = false;

    fn new() -> Self {
        Self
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
    fn process_block(&mut self, inputs: &[&[f64]], outputs: &mut [&mut [f64]], frames: usize) {
        let mut inp = [0.0; 4];
        let mut out = [0.0; 2];
        for i in 0..frames {
            for (c, slot) in inp.iter_mut().enumerate() {
                *slot = inputs
                    .get(c)
                    .and_then(|ch| ch.get(i))
                    .copied()
                    .unwrap_or(0.0);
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

const WIDE_AUX_IN: &[AudioBusSpec] = &[AudioBusSpec {
    name: "Sidechain",
    channels: 2,
    is_main: false,
    optional: true,
}];

struct MultiLayoutSpec;

impl EffectSpec for MultiLayoutSpec {
    type Dsp = MultiLayoutSidechainDsp;
    const NAME: &'static str = "MultiLayout";
    const VENDOR: &'static str = "gedk";
    const VERSION: &'static str = "0.1.0";
    const DESCRIPTION: &'static str = "Mono first layout, wider stereo+sidechain second layout";
    const CLAP_ID: &'static str = "test.multi.layout";
    const LV2_URI: &'static str = "urn:test:multi-layout";
    const VST3_CLASS_ID: [u8; 16] = *b"MultiLayoutVst01";
    const FEATURES: &'static [PluginFeature] = &[PluginFeature::AudioEffect];
    // Narrow mono layout is first; wider multi-bus layout is second.
    const BUS_LAYOUTS: &'static [BusLayoutSpec] = &[
        BusLayoutSpec::mono(),
        BusLayoutSpec {
            main_input_channels: 2,
            main_output_channels: 2,
            aux_inputs: WIDE_AUX_IN,
            aux_outputs: &[],
        },
    ];
    const PARAMS: &'static [ParamSpec] = &[];
}

fn multi_layout_entry() -> &'static GedkDeviceEntryV1 {
    unsafe extern "C" fn desc(out_len: *mut usize) -> *const u8 {
        let json = Box::leak(format_effect_descriptor_json::<MultiLayoutSpec>().into_boxed_str());
        if !out_len.is_null() {
            unsafe { *out_len = json.len() };
        }
        json.as_ptr()
    }
    Box::leak(Box::new(entry_v1::<MultiLayoutSpec>(desc)))
}

#[test]
fn abi_process_f32_wider_multi_bus_and_oversized_calls_allocate_zero_bytes() {
    let mut dev = DynamicDevice::from_entry(multi_layout_entry()).expect("create DynamicDevice");
    dev.prepare(48_000.0, 16);

    let ml = [2.0_f32; 32];
    let mr = [4.0_f32; 32];
    let sl = [0.5_f32; 32];
    let sr = [0.25_f32; 32];
    let extra = [1.0_f32; 32];
    let mut ol = [0.0_f32; 32];
    let mut or = [0.0_f32; 32];
    let mut extra_out = [9.0_f32; 32];
    let mut midi_out = MidiOutList::with_capacity(16);

    let scope = AllocScope::enter();
    {
        // 1. Wider layout than `BUS_LAYOUTS[0]`: 2 input buses (main stereo + sidechain stereo).
        let in0: [&[f32]; 2] = [&ml[..16], &mr[..16]];
        let in1: [&[f32]; 2] = [&sl[..16], &sr[..16]];
        let mut out0: [&mut [f32]; 2] = [&mut ol[..16], &mut or[..16]];
        dev.process_buses_f32(
            &[&in0, &in1],
            &mut [&mut out0],
            16,
            TransportInfo::default(),
            &[],
            &mut midi_out,
            &[],
        );
        assert_eq!(&ol[..16], &[1.0_f32; 16]);
        assert_eq!(&or[..16], &[1.0_f32; 16]);

        // 2. Oversized block: more buses, more channels, and more frames than prepared.
        let in0_wide: [&[f32]; 3] = [&ml, &mr, &extra];
        let in1_wide: [&[f32]; 2] = [&sl, &sr];
        let in2_extra: [&[f32]; 1] = [&extra];
        let mut out0_wide: [&mut [f32]; 2] = [&mut ol, &mut or];
        let mut out1_extra: [&mut [f32]; 1] = [&mut extra_out];
        dev.process_buses_f32(
            &[&in0_wide, &in1_wide, &in2_extra],
            &mut [&mut out0_wide, &mut out1_extra],
            32,
            TransportInfo::default(),
            &[],
            &mut midi_out,
            &[],
        );
    }
    assert_eq!(
        scope.count(),
        0,
        "abi_process_f32 allocated on the audio thread for wider/oversized layouts"
    );
}

/// Runs one block of 32 frames of the stereo test device with these MIDI events.
fn run_stereo_block(
    engine: &mut Engine<ZeroAllocSpec>,
    midi_in: &[MidiEvent],
    midi_out: &mut MidiOutList,
) {
    let input = [0.0_f64; 32];
    let (mut out_l, mut out_r) = ([0.0_f64; 32], [0.0_f64; 32]);
    let in_bus: [&[f64]; 2] = [&input, &input];
    let in_buses: [&[&[f64]]; 1] = [&in_bus];
    let mut out_bus: [&mut [f64]; 2] = [&mut out_l, &mut out_r];
    let mut out_buses: [&mut [&mut [f64]]; 1] = [&mut out_bus];
    let mut ctx = ProcessContext {
        input_buses: &in_buses,
        output_buses: &mut out_buses,
        frames: 32,
        transport: TransportInfo::default(),
        midi_in,
        midi_out,
        param_changes: &[],
    };
    engine.process_buses(&mut ctx);
}

/// One note that ends on sample 10, and `starts` notes that start on that sample.
fn one_note_end_and_note_starts_on_one_sample(starts: usize) -> Vec<MidiEvent> {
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
    let mut events = vec![note(0, 40, true), note(10, 40, false)];
    events.extend((0..starts).map(|n| note(10, (n % 100) as u8, true)));
    events
}

#[test]
fn the_gate_of_one_voice_holds_17_note_starts_back_with_no_allocation() {
    let mut engine = Engine::<ZeroAllocSpec>::new(new_link::<ZeroAllocSpec>());
    engine.prepare(48_000.0, 32);
    let mut midi_out = MidiOutList::with_capacity(64);
    let midi_in = one_note_end_and_note_starts_on_one_sample(17);

    let scope = AllocScope::enter();
    run_stereo_block(&mut engine, &midi_in, &mut midi_out);
    let allocations = scope.count();
    drop(scope);

    assert_eq!(allocations, 0, "the gate allocated on the audio thread");
    assert_eq!(midi_out.dropped(), 0);
    // The device sends each message that it gets. The note end falls on sample 10, and
    // each note start waits one sample for the falling edge of the gate.
    assert_eq!(
        (midi_out[1].sample_offset, midi_out[1].bytes[0]),
        (10, 0x80)
    );
    assert_eq!(
        (midi_out[2].sample_offset, midi_out[2].bytes[0]),
        (11, 0x90)
    );
}

#[test]
fn the_gate_of_one_voice_drops_and_counts_a_note_that_finds_no_room_to_wait() {
    let mut engine = Engine::<ZeroAllocSpec>::new(new_link::<ZeroAllocSpec>());
    engine.prepare(48_000.0, 32);
    let mut midi_out = MidiOutList::with_capacity(64);
    // The gate holds 256 notes back at one time.
    let midi_in = one_note_end_and_note_starts_on_one_sample(300);

    let scope = AllocScope::enter();
    run_stereo_block(&mut engine, &midi_in, &mut midi_out);
    let allocations = scope.count();
    drop(scope);

    assert_eq!(allocations, 0, "the gate allocated on the audio thread");
    assert_eq!(midi_out.dropped(), 44);
}

const ONE_OF_MANY_PARAMS: ParamSpec = ParamSpec {
    number: 1,
    name: "Value",
    label: "Value",
    kind: ParamKind::Continuous,
    default: 0.0,
    min: 0.0,
    max: 1000.0,
    step: 0.01,
    choices: &[],
    scale: ParamScale::Linear,
    hidden: false,
    unit: "",
    midi_cc: None,
    smooth_ms: 0.0,
};

/// The stereo test device with 256 parameters.
struct ManyParamsSpec;

impl EffectSpec for ManyParamsSpec {
    type Dsp = ZeroAllocMidiGainDsp;
    const NAME: &'static str = "ManyParams";
    const VENDOR: &'static str = "gedk";
    const VERSION: &'static str = "0.1.0";
    const DESCRIPTION: &'static str = "A device with 256 parameters";
    const CLAP_ID: &'static str = "test.many.params";
    const LV2_URI: &'static str = "urn:test:many-params";
    const VST3_CLASS_ID: [u8; 16] = *b"ManyParamsTestV1";
    const FEATURES: &'static [PluginFeature] = &[PluginFeature::AudioEffect];
    const BUS_LAYOUTS: &'static [BusLayoutSpec] = &[BusLayoutSpec::stereo()];
    const PARAMS: &'static [ParamSpec] = &[ONE_OF_MANY_PARAMS; 256];
}

/// Runs one block of 32 frames of the device with 256 parameters and these changes.
fn run_many_params_block(engine: &mut Engine<ManyParamsSpec>, changes: &[ParamChange]) -> u64 {
    let input = [0.0_f64; 32];
    let (mut out_l, mut out_r) = ([0.0_f64; 32], [0.0_f64; 32]);
    let in_bus: [&[f64]; 2] = [&input, &input];
    let in_buses: [&[&[f64]]; 1] = [&in_bus];
    let mut midi_out = MidiOutList::with_capacity(16);

    let scope = AllocScope::enter();
    let mut out_bus: [&mut [f64]; 2] = [&mut out_l, &mut out_r];
    let mut out_buses: [&mut [&mut [f64]]; 1] = [&mut out_bus];
    let mut ctx = ProcessContext {
        input_buses: &in_buses,
        output_buses: &mut out_buses,
        frames: 32,
        transport: TransportInfo::default(),
        midi_in: &[],
        midi_out: &mut midi_out,
        param_changes: changes,
    };
    engine.process_buses(&mut ctx);
    scope.count()
}

#[test]
fn one_step_and_one_ramp_for_each_of_256_parameters_in_one_block_allocate_nothing() {
    let mut engine = Engine::<ManyParamsSpec>::new(new_link::<ManyParamsSpec>());
    engine.prepare(48_000.0, 32);
    // A plan update of a host: each parameter steps to a value on the first sample and
    // then moves to its target over 8 samples.
    let changes: Vec<ParamChange> = (0..256)
        .flat_map(|index| {
            [
                ParamChange::step(0, index, 1.0),
                ParamChange::linear(0, index, 100.0 + index as f64, 8),
            ]
        })
        .collect();

    let allocations = run_many_params_block(&mut engine, &changes);

    assert_eq!(
        allocations, 0,
        "the parameter changes allocated on the audio thread"
    );
    for index in 0..256 {
        assert_eq!(engine.param(index), Some(100.0 + index as f64));
    }
}

#[test]
fn a_change_that_the_host_schedules_for_each_of_256_parameters_allocates_nothing() {
    let mut engine = Engine::<ManyParamsSpec>::new(new_link::<ManyParamsSpec>());
    engine.prepare(48_000.0, 32);

    let scope = AllocScope::enter();
    for index in 0..256 {
        engine.schedule_param(ParamChange::step(4, index, 7.0 + index as f64));
    }
    let scheduled = scope.count();
    drop(scope);
    let allocations = run_many_params_block(&mut engine, &[]);

    assert_eq!(scheduled, 0, "`schedule_param` allocated");
    assert_eq!(
        allocations, 0,
        "the parameter changes allocated on the audio thread"
    );
    for index in 0..256 {
        assert_eq!(engine.param(index), Some(7.0 + index as f64));
    }
}

#[test]
fn more_parameter_changes_than_the_engine_has_room_for_keep_their_order_and_allocate_nothing() {
    // The engine has room for four changes for each parameter and one for each frame of
    // its block: 1,056 changes here. Eight steps for each parameter are 2,048.
    let mut engine = Engine::<ManyParamsSpec>::new(new_link::<ManyParamsSpec>());
    engine.prepare(48_000.0, 32);
    let changes: Vec<ParamChange> = (0..8u32)
        .flat_map(|step| {
            (0..256).map(move |index| {
                ParamChange::step(step * 4, index, f64::from(step) * 1000.0 + index as f64)
            })
        })
        .collect();

    let allocations = run_many_params_block(&mut engine, &changes);

    assert_eq!(
        allocations, 0,
        "the parameter changes allocated on the audio thread"
    );
    // Each parameter ends on the value of its last change.
    for index in 0..256 {
        assert_eq!(engine.param(index), Some(7000.0 + index as f64));
    }
}
