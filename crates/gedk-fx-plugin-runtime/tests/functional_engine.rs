//! Seam 1 (Correctness): Runtime integration tests for functional-DSP `process_block` dispatch,
//! smoothing ramps with mixed slider + transport coefficients, `PanelLink` meter/display wiring,
//! and audio-thread zero-allocation guarantees.

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};

use gedk_fx_plugin_runtime::{
    BusLayoutSpec, DisplaySpec, EffectSpec, Engine, MidiIoConfig, MidiOutList, NativeDsp,
    ParamChange, ParamKind, ParamScale, ParamSpec, PluginFeature, ProcessContext, TransportInfo,
    new_link,
};

#[path = "common/alloc_tracker.rs"]
mod alloc_tracker;

use alloc_tracker::AllocScope;

static BLOCK_CALLS: AtomicUsize = AtomicUsize::new(0);
static SAMPLE_CALLS: AtomicUsize = AtomicUsize::new(0);

/// Realistic functional-style `NativeDsp` with:
/// - 2 sliders (`cutoff`, `gain`)
/// - rate-hoisted slider-only (`c_slider`), transport-only (`c_transport`), and mixed (`c_mixed`) coefficients
/// - 2 distinct `Meter` handles (indices 0 and 1)
/// - 2 distinct `DisplayBuffer` handles (indices 0 and 1, length 8 each)
/// - atomic dispatch counters for `process_block` vs `process_sample`
struct FunctionalStyleDsp {
    srate: f64,
    tempo: f64,
    params: [f64; 2],
    slider_dirty: bool,
    transport_dirty: bool,
    c_slider: f64,
    c_transport: f64,
    c_mixed: f64,
    rec_l: f64,
    rec_r: f64,
    meters: [f64; 2],
    disp0: [f64; 8],
    disp0_pos: usize,
    disp1: [f64; 8],
    disp1_pos: usize,
    count_dispatch: bool,
}

impl FunctionalStyleDsp {
    fn new_uncounted() -> Self {
        let mut s = Self::new();
        s.count_dispatch = false;
        s
    }

    fn eval_slider_only(&mut self) {
        self.c_slider = 1.0 - (-2.0 * std::f64::consts::PI * self.params[0] / self.srate).exp();
    }

    fn eval_transport_only(&mut self) {
        self.c_transport = (self.tempo / 120.0).clamp(0.25, 4.0);
    }

    fn eval_slider_and_transport(&mut self) {
        self.c_mixed = self.params[1] * self.c_transport;
    }

    fn refresh_dirty(&mut self) {
        let sd = self.slider_dirty;
        let td = self.transport_dirty;
        if sd {
            self.eval_slider_only();
        }
        if td {
            self.eval_transport_only();
        }
        if sd || td {
            self.eval_slider_and_transport();
            self.slider_dirty = false;
            self.transport_dirty = false;
        }
    }

    #[inline]
    fn step_one(&mut self, in_l: f64, in_r: f64) -> (f64, f64) {
        let y_l = self.rec_l + self.c_slider * (in_l * self.c_mixed - self.rec_l);
        let y_r = self.rec_r + self.c_slider * (in_r * self.c_mixed - self.rec_r);
        self.rec_l = y_l;
        self.rec_r = y_r;

        self.meters[0] = y_l.abs();
        self.meters[1] = y_r.abs();

        self.disp0[self.disp0_pos] = y_l;
        self.disp0_pos = (self.disp0_pos + 1) % self.disp0.len();
        self.disp1[self.disp1_pos] = y_r * 2.0;
        self.disp1_pos = (self.disp1_pos + 1) % self.disp1.len();

        (y_l, y_r)
    }
}

impl NativeDsp for FunctionalStyleDsp {
    const NUM_INPUTS: usize = 2;
    const NUM_OUTPUTS: usize = 2;
    const NUM_PARAMS: usize = 2;
    const NUM_METERS: usize = 2;
    const NUM_DISPLAY_BUFFERS: usize = 2;
    const IS_INSTRUMENT: bool = false;

    fn new() -> Self {
        Self {
            srate: 48_000.0,
            tempo: 120.0,
            params: [1200.0, 0.75],
            slider_dirty: true,
            transport_dirty: true,
            c_slider: 0.0,
            c_transport: 1.0,
            c_mixed: 0.75,
            rec_l: 0.0,
            rec_r: 0.0,
            meters: [0.0; 2],
            disp0: [0.0; 8],
            disp0_pos: 0,
            disp1: [0.0; 8],
            disp1_pos: 0,
            count_dispatch: true,
        }
    }

    fn set_voice_seed(&mut self, _: u32) {}

    fn init(&mut self, sample_rate: f64) {
        self.srate = sample_rate;
        self.reset();
        self.slider_dirty = true;
        self.transport_dirty = true;
        self.refresh_dirty();
    }

    fn reset(&mut self) {
        self.rec_l = 0.0;
        self.rec_r = 0.0;
        self.meters = [0.0; 2];
        self.disp0 = [0.0; 8];
        self.disp0_pos = 0;
        self.disp1 = [0.0; 8];
        self.disp1_pos = 0;
    }

    fn set_param(&mut self, index: usize, value: f64) {
        if index < self.params.len() {
            self.params[index] = value;
            self.slider_dirty = true;
        }
    }

    fn get_param(&self, index: usize) -> f64 {
        self.params.get(index).copied().unwrap_or(0.0)
    }

    fn apply_sliders(&mut self) {
        self.slider_dirty = true;
        self.refresh_dirty();
    }

    fn set_transport(&mut self, tempo: f64, _: i32, _: f64, _: f64, _: i32, _: i32) {
        if tempo.to_bits() != self.tempo.to_bits() {
            self.tempo = tempo;
            self.transport_dirty = true;
        }
    }

    fn push_midi_short(&mut self, _: u32, _: u8, _: u8, _: u8) {}
    fn push_midi_sysex(&mut self, _: u32, _: &[u8]) {}
    fn drain_midi_out(&mut self, _: &mut dyn FnMut(u32, &[u8])) {}
    fn load_resource_bytes(&mut self, _: &str, _: &[u8]) {}
    fn load_audio_resource(&mut self, _: &str, _: usize, _: f64, _: &[f64]) {}
    fn set_gmem(&mut self, _: Option<Arc<Vec<AtomicU64>>>) {}

    fn begin_block(&mut self, _frames: usize) {
        self.refresh_dirty();
    }

    fn process_sample(&mut self, inputs: &[f64], outputs: &mut [f64]) {
        if self.count_dispatch {
            SAMPLE_CALLS.fetch_add(1, Ordering::Relaxed);
        }
        let (y_l, y_r) = self.step_one(
            inputs.first().copied().unwrap_or(0.0),
            inputs.get(1).copied().unwrap_or(0.0),
        );
        if let Some(o) = outputs.get_mut(0) {
            *o = y_l;
        }
        if let Some(o) = outputs.get_mut(1) {
            *o = y_r;
        }
    }

    fn process_block(&mut self, inputs: &[&[f64]], outputs: &mut [&mut [f64]], frames: usize) {
        if self.count_dispatch {
            BLOCK_CALLS.fetch_add(1, Ordering::Relaxed);
        }
        self.begin_block(frames);
        for i in 0..frames {
            let in_l = inputs
                .first()
                .and_then(|c| c.get(i))
                .copied()
                .unwrap_or(0.0);
            let in_r = inputs.get(1).and_then(|c| c.get(i)).copied().unwrap_or(0.0);
            let (y_l, y_r) = self.step_one(in_l, in_r);
            if let Some(ch) = outputs.get_mut(0) {
                ch[i] = y_l;
            }
            if let Some(ch) = outputs.get_mut(1) {
                ch[i] = y_r;
            }
        }
    }

    fn read_meter(&self, index: usize) -> f64 {
        self.meters.get(index).copied().unwrap_or(0.0)
    }

    fn write_meter(&mut self, index: usize, value: f64) {
        if let Some(slot) = self.meters.get_mut(index) {
            *slot = value;
        }
    }

    fn display_buffer(&self, index: usize) -> &[f64] {
        match index {
            0 => &self.disp0,
            1 => &self.disp1,
            _ => &[],
        }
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

struct FunctionalSpec;

impl EffectSpec for FunctionalSpec {
    type Dsp = FunctionalStyleDsp;
    const NAME: &'static str = "FunctionalEngineTest";
    const VENDOR: &'static str = "gedk";
    const VERSION: &'static str = "0.1.0";
    const DESCRIPTION: &'static str = "Functional engine integration test";
    const CLAP_ID: &'static str = "test.functional.engine";
    const LV2_URI: &'static str = "urn:test:functional-engine";
    const VST3_CLASS_ID: [u8; 16] = *b"FuncEngineTest01";
    const FEATURES: &'static [PluginFeature] = &[PluginFeature::AudioEffect];
    const BUS_LAYOUTS: &'static [BusLayoutSpec] = &[BusLayoutSpec::stereo()];
    const PARAMS: &'static [ParamSpec] = &[
        ParamSpec {
            number: 1,
            name: "Cutoff",
            label: "Cutoff",
            kind: ParamKind::Continuous,
            default: 1200.0,
            min: 80.0,
            max: 16000.0,
            step: 1.0,
            choices: &[],
            scale: ParamScale::Linear,
            hidden: false,
            unit: "Hz",
            midi_cc: None,
            smooth_ms: 0.0,
        },
        ParamSpec {
            number: 2,
            name: "Gain",
            label: "Gain",
            kind: ParamKind::Continuous,
            default: 0.75,
            min: 0.0,
            max: 4.0,
            step: 0.01,
            choices: &[],
            scale: ParamScale::Linear,
            hidden: false,
            unit: "",
            midi_cc: None,
            smooth_ms: 2.0,
        },
    ];
    const METERS: &'static [&'static str] = &["L_ABS", "R_ABS"];
    const DISPLAYS: &'static [DisplaySpec] = &[
        DisplaySpec {
            name: "RING_L",
            len: 8,
        },
        DisplaySpec {
            name: "RING_R",
            len: 8,
        },
    ];
    const MIDI_INPUT: MidiIoConfig = MidiIoConfig::None;
    const MIDI_OUTPUT: MidiIoConfig = MidiIoConfig::None;
}

#[test]
fn engine_dispatches_process_block_handles_ramps_panel_link_and_zero_allocs() {
    BLOCK_CALLS.store(0, Ordering::Relaxed);
    SAMPLE_CALLS.store(0, Ordering::Relaxed);

    let link = new_link::<FunctionalSpec>();
    let mut engine = Engine::<FunctionalSpec>::new(link.clone());
    engine.prepare(48_000.0, 256);

    let mut ref_dsp = FunctionalStyleDsp::new_uncounted();
    ref_dsp.init(48_000.0);

    let frames = 64usize;
    let in_l: Vec<f64> = (0..frames)
        .map(|i| ((i as f64) * 0.13).sin() * 0.8)
        .collect();
    let in_r: Vec<f64> = (0..frames)
        .map(|i| ((i as f64) * 0.19 + 0.5).cos() * 0.5)
        .collect();
    let in_bus: [&[f64]; 2] = [in_l.as_slice(), in_r.as_slice()];
    let in_buses: [&[&[f64]]; 1] = [&in_bus];
    let mut out_l = vec![0.0_f64; frames];
    let mut out_r = vec![0.0_f64; frames];
    let mut ref_out_l = vec![0.0_f64; frames];
    let mut ref_out_r = vec![0.0_f64; frames];
    let mut midi_out = MidiOutList::with_capacity(16);

    // 1. Steady-state block (no active ramps) -> MUST dispatch to `process_block` with ZERO audio-thread allocs!
    {
        let scope = AllocScope::enter();
        let mut out_bus: [&mut [f64]; 2] = [out_l.as_mut_slice(), out_r.as_mut_slice()];
        let mut out_buses: [&mut [&mut [f64]]; 1] = [&mut out_bus];
        let mut ctx = ProcessContext {
            input_buses: &in_buses,
            output_buses: &mut out_buses,
            frames,
            transport: TransportInfo {
                tempo: 140.0,
                play_state: 1,
                ..TransportInfo::default()
            },
            midi_in: &[],
            midi_out: &mut midi_out,
            param_changes: &[],
        };
        engine.process_buses(&mut ctx);
        assert_eq!(
            scope.count(),
            0,
            "Engine::process_buses allocated on steady-state process_block path"
        );
    }

    assert_eq!(
        BLOCK_CALLS.load(Ordering::Relaxed),
        1,
        "steady-state single-voice span must invoke process_block"
    );
    assert_eq!(
        SAMPLE_CALLS.load(Ordering::Relaxed),
        0,
        "steady-state single-voice span must not fall back to process_sample"
    );

    // Drive direct reference DSP identically and check bit-exact match.
    ref_dsp.set_transport(140.0, 1, 0.0, 0.0, 4, 4);
    ref_dsp.process_block(
        &[in_l.as_slice(), in_r.as_slice()],
        &mut [ref_out_l.as_mut_slice(), ref_out_r.as_mut_slice()],
        frames,
    );
    for i in 0..frames {
        assert_eq!(
            out_l[i].to_bits(),
            ref_out_l[i].to_bits(),
            "L steady-state mismatch at {i}"
        );
        assert_eq!(
            out_r[i].to_bits(),
            ref_out_r[i].to_bits(),
            "R steady-state mismatch at {i}"
        );
    }

    // Verify PanelLink received distinct meter & display buffer values at matching indices 0 & 1!
    let (m0, _) = link.meter_versioned(0).expect("meter 0");
    let (m1, _) = link.meter_versioned(1).expect("meter 1");
    assert_eq!(m0.to_bits(), ref_dsp.read_meter(0).to_bits());
    assert_eq!(m1.to_bits(), ref_dsp.read_meter(1).to_bits());
    assert_ne!(m0.to_bits(), m1.to_bits(), "expected distinct meter values");

    let mut d0 = [0.0_f64; 8];
    let mut d1 = [0.0_f64; 8];
    let (n0, _) = link.read_display_versioned(0, &mut d0).expect("display 0");
    let (n1, _) = link.read_display_versioned(1, &mut d1).expect("display 1");
    assert_eq!(n0, 8);
    assert_eq!(n1, 8);
    assert_eq!(&d0[..], ref_dsp.display_buffer(0));
    assert_eq!(&d1[..], ref_dsp.display_buffer(1));
    assert_ne!(d0, d1, "expected distinct display buffer contents");

    // 2. Active linear parameter ramp + tempo change -> MUST stay zero-alloc, use per-sample ramp
    //    stepping during the ramp span, and update mixed slider+transport coefficients!
    let changes = [ParamChange::linear(8, 1, 2.0, 32)];
    {
        let scope = AllocScope::enter();
        let mut out_bus: [&mut [f64]; 2] = [out_l.as_mut_slice(), out_r.as_mut_slice()];
        let mut out_buses: [&mut [&mut [f64]]; 1] = [&mut out_bus];
        let mut ctx = ProcessContext {
            input_buses: &in_buses,
            output_buses: &mut out_buses,
            frames,
            transport: TransportInfo {
                tempo: 180.0,
                play_state: 1,
                ..TransportInfo::default()
            },
            midi_in: &[],
            midi_out: &mut midi_out,
            param_changes: &changes,
        };
        engine.process_buses(&mut ctx);
        assert_eq!(
            scope.count(),
            0,
            "Engine::process_buses allocated during ramped span"
        );
    }
    assert!(
        SAMPLE_CALLS.load(Ordering::Relaxed) > 0,
        "active ramp must step through process_sample"
    );
    assert!(out_l.iter().all(|v| v.is_finite()));
    assert!(out_r.iter().all(|v| v.is_finite()));

    // 3. Once ramp finishes, subsequent steady-state blocks resume `process_block` dispatch cleanly!
    let blocks_before = BLOCK_CALLS.load(Ordering::Relaxed);
    let samples_before = SAMPLE_CALLS.load(Ordering::Relaxed);
    {
        let scope = AllocScope::enter();
        let mut out_bus: [&mut [f64]; 2] = [out_l.as_mut_slice(), out_r.as_mut_slice()];
        let mut out_buses: [&mut [&mut [f64]]; 1] = [&mut out_bus];
        let mut ctx = ProcessContext {
            input_buses: &in_buses,
            output_buses: &mut out_buses,
            frames,
            transport: TransportInfo {
                tempo: 180.0,
                play_state: 1,
                ..TransportInfo::default()
            },
            midi_in: &[],
            midi_out: &mut midi_out,
            param_changes: &[],
        };
        engine.process_buses(&mut ctx);
        assert_eq!(scope.count(), 0);
    }
    assert_eq!(BLOCK_CALLS.load(Ordering::Relaxed), blocks_before + 1);
    assert_eq!(SAMPLE_CALLS.load(Ordering::Relaxed), samples_before);
}
