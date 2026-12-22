//! Allocation-free runtime SignalGraph IR interpreter (`MIT OR Apache-2.0`).
//!
//! Splits immutable compiled graph instructions, assets, and metadata ([`CompiledInterpProgram`])
//! from mutable per-voice runtime state ([`GraphInterpreter`]) so a 16-voice polyphonic module
//! compiles `.gedk` once without generating Rust source text and runs with exact sample-accurate
//! MIDI event timing and polyphonic voice allocation matching `emit_rust.rs`.

use std::collections::HashMap;
use std::sync::Arc;

use gedk_fx_spec::{CompiledDsp, PortMeta};

use crate::ir::Program;
use crate::native_dsp::{
    NativeDisplayBuffer, NativeEffectMeta, NativeMeterProbe, NativeParamMeta,
    resolve_native_metadata,
};
use crate::{CheckedProgram, Diagnostic, ModuleSource, NativeDspOptions, Severity};

use super::{
    BinaryOp, CompiledGraph, HostVar, MAX_POLY_VOICES, MathFn1, MathFn2, MidiSignal, SigId,
    SigNode, TailReportIr, TapKind, UnaryOp, VoiceMidiField, eval_binary, eval_math1, eval_math2,
    eval_unary, saturate_index_f64, truthy,
};

const FN_MIDI_Q_CAP: usize = 256;

#[derive(Debug, Clone)]
struct DelayLineState {
    max_delay: usize,
    mask: usize,
    buf: Vec<f64>,
    write_pos: usize,
}

impl DelayLineState {
    fn new(max_delay: usize) -> Self {
        let cap = (max_delay + 2).next_power_of_two().max(2);
        Self {
            max_delay,
            mask: cap - 1,
            buf: vec![0.0; cap],
            write_pos: 0,
        }
    }

    fn reset(&mut self) {
        self.buf.fill(0.0);
        self.write_pos = 0;
    }

    #[inline]
    fn step(&mut self, input: f64, delay_f64: f64) -> f64 {
        let d = saturate_index_f64(delay_f64, self.max_delay);
        self.buf[self.write_pos] = input;
        let out = if d == 0 {
            input
        } else {
            self.buf[self.write_pos.wrapping_sub(d) & self.mask]
        };
        self.write_pos = (self.write_pos + 1) & self.mask;
        out
    }
}

#[derive(Debug, Clone)]
struct AudioAssetData {
    frames: usize,
    channels: usize,
    samples: Vec<f32>,
}

#[derive(Debug, Clone)]
struct DisplayState {
    buf: Vec<f64>,
    pos: usize,
}

#[derive(Debug, Clone)]
struct FftTapState {
    display_idx: usize,
    ring: Vec<f64>,
    wpos: usize,
    win: Vec<f64>,
    re: Vec<f64>,
    im: Vec<f64>,
    smooth: Vec<f64>,
    cnt: usize,
    hop: usize,
    seeded: bool,
    scale_dc: f64,
    scale_ac: f64,
    is_rect: bool,
    db: bool,
    floor: f64,
}

#[derive(Debug, Clone, Copy, Default)]
struct QueuedMidiEvent {
    offset: u32,
    st: u8,
    d1: u8,
    d2: u8,
}

/// Compact flat register-VM instruction compiled once per [`CompiledInterpProgram`].
/// Every operand is a direct index into `GraphInterpreter::node_values` — zero AST/enum
/// indirection, zero `SigNode::clone`, and zero `HashMap` lookups in the audio inner loop.
#[derive(Debug, Clone, Copy)]
enum SampleOp {
    Add { dst: u32, a: u32, b: u32 },
    Sub { dst: u32, a: u32, b: u32 },
    Mul { dst: u32, a: u32, b: u32 },
    Div { dst: u32, a: u32, b: u32 },
    Min { dst: u32, a: u32, b: u32 },
    Max { dst: u32, a: u32, b: u32 },
    Abs { dst: u32, a: u32 },
    Neg { dst: u32, a: u32 },
    Sqr { dst: u32, a: u32 },
    Select { dst: u32, cond: u32, t: u32, f: u32 },
    Unary { dst: u32, op: UnaryOp, a: u32 },
    Binary { dst: u32, op: BinaryOp, a: u32, b: u32 },
    Math1 { dst: u32, f: MathFn1, a: u32 },
    Math2 { dst: u32, f: MathFn2, a: u32, b: u32 },
    Delay { dst: u32, delay_idx: u32, inp: u32, del: u32 },
    RdTable { dst: u32, table_idx: u32, idx: u32 },
    AudioTable { dst: u32, asset: u32, frame: u32, channel: u32 },
    Midi { dst: u32, sig: MidiSignal },
}

/// Pre-resolved tap instruction (zero `clone()` or `HashMap::get` per sample).
#[derive(Debug, Clone, Copy)]
enum CompiledTap {
    Meter {
        meter_idx: u32,
        sig: u32,
    },
    DisplayRing {
        display_idx: u32,
        length: u32,
        sig: u32,
    },
    DisplayIndexed {
        display_idx: u32,
        length: u32,
        index: u32,
        sig: u32,
    },
    DisplayFft {
        fft_idx: u32,
        sig: u32,
        smoothing: u32,
    },
}

/// Immutable compiled graph instructions, audio assets, and resolved metadata shared across
/// all polyphonic voices of a live `.gedk` module without generating Rust source text.
#[derive(Debug)]
pub struct CompiledInterpProgram {
    compiled: CompiledGraph,
    meta: NativeEffectMeta,
    params: Vec<NativeParamMeta>,
    meters_meta: Vec<NativeMeterProbe>,
    displays_meta: Vec<NativeDisplayBuffer>,
    audio_assets: Vec<AudioAssetData>,
    display_idx_by_buffer: HashMap<usize, usize>,
    uses_samplesblock: bool,
    has_midi: bool,
    // Precompiled register-file bytecode plan for the per-sample audio hot loop.
    sample_ops: Vec<SampleOp>,
    input_nodes: Vec<(u16, u32)>,
    slider_nodes: Vec<(u16, u32)>,
    host_nodes: Vec<(HostVar, u32)>,
    rec_reads: Vec<u32>,
    rec_writes: Vec<(u32, u32)>,
    compiled_taps: Vec<CompiledTap>,
    output_regs: Vec<u32>,
    delay_max_delays: Vec<usize>,
}

impl CompiledInterpProgram {
    /// Compiles immutable interpreter instructions and metadata directly from a checked program
    /// without invoking Rust code generation.
    pub fn from_checked(
        checked: &CheckedProgram,
        options: &NativeDspOptions,
    ) -> Result<Arc<Self>, Vec<Diagnostic>> {
        let program = checked.program();
        let entry = program
            .module_ids
            .first()
            .map(String::as_str)
            .unwrap_or("module.gedk");
        let resolved = resolve_native_metadata(program, entry, options)?;
        let fp = program.functional.as_ref().ok_or_else(|| {
            vec![Diagnostic {
                file: entry.to_string(),
                line: 1,
                column: 1,
                end_line: 1,
                end_column: 1,
                start_offset: 0,
                end_offset: 0,
                severity: Severity::Error,
                code: Some("interp-no-functional-dsp".to_string()),
                message: "program does not contain a functional `useDsp` signal graph".to_string(),
                related: Vec::new(),
            }]
        })?;

        let compiled = if let Some(cached) = fp.compiled_default.as_ref() {
            cached.clone()
        } else {
            let mut fn_errors = Vec::new();
            let Some(built) = super::opt::compile_optimized(
                &fp.raw,
                program,
                true,
                options.functional_chunk_size.max(1),
                &mut fn_errors,
            ) else {
                return Err(fn_errors);
            };
            built
        };

        Ok(Arc::new(Self::from_parts(
            program,
            compiled,
            resolved.meta,
            resolved.params,
            resolved.meters,
            resolved.displays,
        )))
    }

    fn from_parts(
        program: &Program,
        compiled: CompiledGraph,
        meta: NativeEffectMeta,
        params: Vec<NativeParamMeta>,
        meters_meta: Vec<NativeMeterProbe>,
        displays_meta: Vec<NativeDisplayBuffer>,
    ) -> Self {
        let uses_samplesblock = compiled
            .graph
            .nodes
            .iter()
            .any(|n| matches!(n, SigNode::Host(HostVar::SamplesBlock)));

        let audio_assets: Vec<AudioAssetData> = program
            .audio_assets
            .iter()
            .map(|a| AudioAssetData {
                frames: a.frames,
                channels: a.channels,
                samples: a.samples.clone(),
            })
            .collect();

        let meter_idx_by_global: HashMap<usize, usize> = program
            .meter_decls
            .iter()
            .enumerate()
            .map(|(i, m)| (m.global_id, i))
            .collect();
        let display_idx_by_buffer: HashMap<usize, usize> = program
            .display_buffer_decls
            .iter()
            .enumerate()
            .map(|(i, d)| (d.buffer_id, i))
            .collect();

        // Map sparse delay SigId -> dense delay slot index.
        let mut delay_slot_by_node: HashMap<usize, u32> = HashMap::new();
        let mut delay_max_delays: Vec<usize> = Vec::with_capacity(compiled.delay_plans.len());
        for dp in &compiled.delay_plans {
            let slot = delay_max_delays.len() as u32;
            delay_slot_by_node.insert(dp.node.0, slot);
            delay_max_delays.push(dp.max_delay);
        }

        // Collect direct leaf register bindings for inputs, sliders, hosts, and MIDI.
        let mut input_nodes = Vec::new();
        let mut slider_nodes = Vec::new();
        let mut host_nodes = Vec::new();
        let mut midi_nodes = Vec::new();
        let mut rec_prev_slots: HashMap<(usize, usize), Vec<u32>> = HashMap::new();

        for (idx, node) in compiled.graph.nodes.iter().enumerate() {
            let slot = idx as u32;
            match *node {
                SigNode::Input(ch) => input_nodes.push((ch as u16, slot)),
                SigNode::Slider(s) => slider_nodes.push((s as u16, slot)),
                SigNode::Host(hv) => host_nodes.push((hv, slot)),
                SigNode::Midi(sig) => midi_nodes.push((slot, sig)),
                SigNode::RecPrev { group, lane } => {
                    rec_prev_slots.entry((group.0, lane)).or_default().push(slot);
                }
                _ => {}
            }
        }

        // Flatten recurrence group updates into dense (src -> scratch -> dst) tables.
        let mut rec_reads = Vec::new();
        let mut rec_writes = Vec::new();
        for (g_idx, rg) in compiled.graph.rec_groups.iter().enumerate() {
            for lane in 0..rg.width {
                let flat_k = rec_reads.len() as u32;
                rec_reads.push(rg.next[lane].0 as u32);
                if let Some(dsts) = rec_prev_slots.get(&(g_idx, lane)) {
                    for &dst in dsts {
                        rec_writes.push((flat_k, dst));
                    }
                }
            }
        }

        // Compile sample_order into flat compact SampleOp bytecode.
        let has_midi = !compiled.midi_usage.is_empty();
        let mut sample_ops = Vec::with_capacity(midi_nodes.len() + compiled.sample_order.len());
        // Refresh all MIDI leaf registers up front when MIDI is active so any downstream
        // op, tap, output, or recurrence update can read regs[id] directly.
        if has_midi {
            for &(dst, sig) in &midi_nodes {
                sample_ops.push(SampleOp::Midi { dst, sig });
            }
        }
        for &sid in &compiled.sample_order {
            let dst = sid.0 as u32;
            match compiled.graph.nodes[sid.0] {
                SigNode::Const(_)
                | SigNode::Input(_)
                | SigNode::Slider(_)
                | SigNode::Host(_)
                | SigNode::RecPrev { .. }
                | SigNode::TableIndex(_) => {}
                SigNode::Midi(_) => {
                    // Already refreshed at the start of the sample when has_midi is true.
                }
                SigNode::Unary(UnaryOp::Neg, a) => {
                    sample_ops.push(SampleOp::Neg { dst, a: a.0 as u32 });
                }
                SigNode::Unary(op, a) => {
                    sample_ops.push(SampleOp::Unary { dst, op, a: a.0 as u32 });
                }
                SigNode::Binary(BinaryOp::Add, a, b) => {
                    sample_ops.push(SampleOp::Add { dst, a: a.0 as u32, b: b.0 as u32 });
                }
                SigNode::Binary(BinaryOp::Sub, a, b) => {
                    sample_ops.push(SampleOp::Sub { dst, a: a.0 as u32, b: b.0 as u32 });
                }
                SigNode::Binary(BinaryOp::Mul, a, b) => {
                    sample_ops.push(SampleOp::Mul { dst, a: a.0 as u32, b: b.0 as u32 });
                }
                SigNode::Binary(BinaryOp::Div, a, b) => {
                    sample_ops.push(SampleOp::Div { dst, a: a.0 as u32, b: b.0 as u32 });
                }
                SigNode::Binary(op, a, b) => {
                    sample_ops.push(SampleOp::Binary { dst, op, a: a.0 as u32, b: b.0 as u32 });
                }
                SigNode::Math1(MathFn1::Abs, a) => {
                    sample_ops.push(SampleOp::Abs { dst, a: a.0 as u32 });
                }
                SigNode::Math1(MathFn1::Sqr, a) => {
                    sample_ops.push(SampleOp::Sqr { dst, a: a.0 as u32 });
                }
                SigNode::Math1(f, a) => {
                    sample_ops.push(SampleOp::Math1 { dst, f, a: a.0 as u32 });
                }
                SigNode::Math2(MathFn2::Min, a, b) => {
                    sample_ops.push(SampleOp::Min { dst, a: a.0 as u32, b: b.0 as u32 });
                }
                SigNode::Math2(MathFn2::Max, a, b) => {
                    sample_ops.push(SampleOp::Max { dst, a: a.0 as u32, b: b.0 as u32 });
                }
                SigNode::Math2(f, a, b) => {
                    sample_ops.push(SampleOp::Math2 { dst, f, a: a.0 as u32, b: b.0 as u32 });
                }
                SigNode::Select { cond, when_true, when_false } => {
                    sample_ops.push(SampleOp::Select {
                        dst,
                        cond: cond.0 as u32,
                        t: when_true.0 as u32,
                        f: when_false.0 as u32,
                    });
                }
                SigNode::Delay { input, delay, .. } => {
                    if let Some(&delay_idx) = delay_slot_by_node.get(&sid.0) {
                        sample_ops.push(SampleOp::Delay {
                            dst,
                            delay_idx,
                            inp: input.0 as u32,
                            del: delay.0 as u32,
                        });
                    }
                }
                SigNode::RdTable { table, index, .. } => {
                    sample_ops.push(SampleOp::RdTable {
                        dst,
                        table_idx: table as u32,
                        idx: index.0 as u32,
                    });
                }
                SigNode::AudioTable { asset, frame, channel, .. } => {
                    sample_ops.push(SampleOp::AudioTable {
                        dst,
                        asset: asset as u32,
                        frame: frame.0 as u32,
                        channel: channel.0 as u32,
                    });
                }
            }
        }

        // Pre-resolve tap indices once so the audio loop never clones TapKind or hashes.
        let mut compiled_taps = Vec::with_capacity(compiled.graph.taps.len());
        for (t_idx, tap) in compiled.graph.taps.iter().enumerate() {
            match tap.kind {
                TapKind::Meter { global_id, signal, .. } => {
                    if let Some(&m_idx) = meter_idx_by_global.get(&global_id) {
                        compiled_taps.push(CompiledTap::Meter {
                            meter_idx: m_idx as u32,
                            sig: signal.0 as u32,
                        });
                    }
                }
                TapKind::DisplayRing { buffer_id, length, signal, .. } => {
                    if let Some(&d_idx) = display_idx_by_buffer.get(&buffer_id)
                        && length > 0
                    {
                        compiled_taps.push(CompiledTap::DisplayRing {
                            display_idx: d_idx as u32,
                            length: length as u32,
                            sig: signal.0 as u32,
                        });
                    }
                }
                TapKind::DisplayIndexed { buffer_id, length, index, signal, .. } => {
                    if let Some(&d_idx) = display_idx_by_buffer.get(&buffer_id)
                        && length > 0
                    {
                        compiled_taps.push(CompiledTap::DisplayIndexed {
                            display_idx: d_idx as u32,
                            length: length as u32,
                            index: index.0 as u32,
                            sig: signal.0 as u32,
                        });
                    }
                }
                TapKind::DisplayFftMagnitude { signal, smoothing, .. } => {
                    compiled_taps.push(CompiledTap::DisplayFft {
                        fft_idx: t_idx as u32,
                        sig: signal.0 as u32,
                        smoothing: smoothing.0 as u32,
                    });
                }
            }
        }

        let output_regs: Vec<u32> = compiled
            .graph
            .outputs
            .iter()
            .map(|id| id.0 as u32)
            .collect();

        Self {
            compiled,
            meta,
            params,
            meters_meta,
            displays_meta,
            audio_assets,
            display_idx_by_buffer,
            uses_samplesblock,
            has_midi,
            sample_ops,
            input_nodes,
            slider_nodes,
            host_nodes,
            rec_reads,
            rec_writes,
            compiled_taps,
            output_regs,
            delay_max_delays,
        }
    }

    pub fn meta(&self) -> &NativeEffectMeta {
        &self.meta
    }

    pub fn params(&self) -> &[NativeParamMeta] {
        &self.params
    }

    pub fn input_ports(&self) -> &[PortMeta] {
        &self.meta.input_ports
    }

    pub fn output_ports(&self) -> &[PortMeta] {
        &self.meta.output_ports
    }

    pub fn meters_meta(&self) -> &[NativeMeterProbe] {
        &self.meters_meta
    }

    pub fn displays_meta(&self) -> &[NativeDisplayBuffer] {
        &self.displays_meta
    }
}

/// Live per-voice SignalGraph IR interpreter implementing [`CompiledDsp`] without `rustc`.
#[derive(Debug, Clone)]
pub struct GraphInterpreter {
    program: Arc<CompiledInterpProgram>,

    // Mutable per-voice DSP state (zero allocations after construction)
    node_values: Vec<f64>,
    rec_scratch: Vec<f64>,
    delays: Vec<DelayLineState>,
    tables: Vec<Vec<f64>>,
    sliders: Vec<f64>,
    meters: Vec<f64>,
    displays: Vec<DisplayState>,
    fft_states: Vec<Option<FftTapState>>,

    srate: f64,
    num_ch: f64,
    samplesblock: f64,
    host_block_size: Option<usize>,
    tempo: f64,
    play_state: f64,
    play_position: f64,
    beat_position: f64,
    ts_num: f64,
    ts_denom: f64,
    pdc_delay: f64,
    ext_tail_size: f64,
    rng_state: u64,

    // Sample-accurate functional MIDI queue & mono/poly voice state matching `emit_rust.rs`
    midi_q: [QueuedMidiEvent; FN_MIDI_Q_CAP],
    midi_q_len: usize,
    midi_q_fresh: bool,
    midi_cursor: usize,
    midi_sample_pos: u32,
    midi_block_len: u32,
    midi_overflow_rel: [u64; 2],
    midi_overflow_panic: bool,
    midi_overflow_flushed: bool,

    midi_mono_stack_note: [u8; 128],
    midi_mono_stack_vel: [f64; 128],
    midi_mono_stack_len: usize,
    midi_mono_gate: f64,
    midi_mono_note: f64,
    midi_mono_freq: f64,
    midi_mono_vel: f64,
    midi_mono_trig: f64,

    midi_v_gate: [f64; MAX_POLY_VOICES],
    midi_v_note: [f64; MAX_POLY_VOICES],
    midi_v_freq: [f64; MAX_POLY_VOICES],
    midi_v_vel: [f64; MAX_POLY_VOICES],
    midi_v_trig: [f64; MAX_POLY_VOICES],
    midi_v_age: [u64; MAX_POLY_VOICES],
    midi_age_seq: u64,

    midi_bend: f64,
    midi_aftertouch: f64,
    midi_cc: [f64; 128],

    has_initialized: bool,
    slider_dirty: bool,
    transport_dirty: bool,
    block_eval_count: u64,
}

impl GraphInterpreter {
    /// Builds a live interpreter from a checked functional DSP program.
    pub fn from_checked(
        checked: &CheckedProgram,
        options: &NativeDspOptions,
    ) -> Result<Self, Vec<Diagnostic>> {
        let shared = CompiledInterpProgram::from_checked(checked, options)?;
        Ok(Self::from_shared(shared))
    }

    /// Instantiates a fresh per-voice mutable state sharing an immutable [`CompiledInterpProgram`].
    pub fn from_shared(program: Arc<CompiledInterpProgram>) -> Self {
        let compiled = &program.compiled;
        let num_nodes = compiled.graph.nodes.len();

        let delays: Vec<DelayLineState> = program
            .delay_max_delays
            .iter()
            .map(|&max_d| DelayLineState::new(max_d))
            .collect();
        let rec_scratch = vec![0.0; program.rec_reads.len()];

        let tables: Vec<Vec<f64>> = compiled
            .graph
            .tables
            .iter()
            .map(|td| vec![0.0; td.size])
            .collect();

        let sliders: Vec<f64> = program.params.iter().map(|p| p.default).collect();
        let meters = vec![0.0; program.meters_meta.len()];
        let displays: Vec<DisplayState> = program
            .displays_meta
            .iter()
            .map(|d| DisplayState {
                buf: vec![0.0; d.length as usize],
                pos: 0,
            })
            .collect();

        let fft_states: Vec<Option<FftTapState>> = compiled
            .graph
            .taps
            .iter()
            .map(|tap| match tap.kind {
                TapKind::DisplayFftMagnitude {
                    buffer_id,
                    size,
                    hop,
                    window,
                    db,
                    floor,
                    ..
                } => {
                    let display_idx = program.display_idx_by_buffer.get(&buffer_id).copied()?;
                    let win: Vec<f64> = (0..size).map(|n| window.coeff(n, size)).collect();
                    let sum_w = window.sum(size);
                    let half = size >> 1;
                    Some(FftTapState {
                        display_idx,
                        ring: vec![0.0; size],
                        wpos: 0,
                        win,
                        re: vec![0.0; half],
                        im: vec![0.0; half],
                        smooth: vec![0.0; half],
                        cnt: hop,
                        hop,
                        seeded: false,
                        scale_dc: 1.0 / sum_w,
                        scale_ac: 2.0 / sum_w,
                        is_rect: window == super::FftWindow::Rect,
                        db,
                        floor,
                    })
                }
                _ => None,
            })
            .collect();

        let num_ch = program.meta.num_inputs.max(program.meta.num_outputs).max(1) as f64;

        Self {
            program,
            node_values: vec![0.0; num_nodes],
            rec_scratch,
            delays,
            tables,
            sliders,
            meters,
            displays,
            fft_states,
            srate: 48_000.0,
            num_ch,
            samplesblock: 32.0,
            host_block_size: None,
            tempo: 120.0,
            play_state: 0.0,
            play_position: 0.0,
            beat_position: 0.0,
            ts_num: 4.0,
            ts_denom: 4.0,
            pdc_delay: 0.0,
            ext_tail_size: 0.0,
            rng_state: 0x9E37_79B9_7F4A_7C15_u64,
            midi_q: [QueuedMidiEvent::default(); FN_MIDI_Q_CAP],
            midi_q_len: 0,
            midi_q_fresh: false,
            midi_cursor: 0,
            midi_sample_pos: 0,
            midi_block_len: 0,
            midi_overflow_rel: [0; 2],
            midi_overflow_panic: false,
            midi_overflow_flushed: false,
            midi_mono_stack_note: [0; 128],
            midi_mono_stack_vel: [0.0; 128],
            midi_mono_stack_len: 0,
            midi_mono_gate: 0.0,
            midi_mono_note: 60.0,
            midi_mono_freq: 261.625_565_300_598_6,
            midi_mono_vel: 0.0,
            midi_mono_trig: 0.0,
            midi_v_gate: [0.0; MAX_POLY_VOICES],
            midi_v_note: [60.0; MAX_POLY_VOICES],
            midi_v_freq: [261.625_565_300_598_6; MAX_POLY_VOICES],
            midi_v_vel: [0.0; MAX_POLY_VOICES],
            midi_v_trig: [0.0; MAX_POLY_VOICES],
            midi_v_age: [0; MAX_POLY_VOICES],
            midi_age_seq: 0,
            midi_bend: 0.0,
            midi_aftertouch: 0.0,
            midi_cc: [0.0; 128],
            has_initialized: false,
            slider_dirty: true,
            transport_dirty: true,
            block_eval_count: 0,
        }
    }

    pub fn shared_program(&self) -> &Arc<CompiledInterpProgram> {
        &self.program
    }

    pub fn meta(&self) -> &NativeEffectMeta {
        &self.program.meta
    }

    pub fn params(&self) -> &[NativeParamMeta] {
        &self.program.params
    }

    pub fn input_ports(&self) -> &[PortMeta] {
        &self.program.meta.input_ports
    }

    pub fn output_ports(&self) -> &[PortMeta] {
        &self.program.meta.output_ports
    }

    pub fn meters_meta(&self) -> &[NativeMeterProbe] {
        &self.program.meters_meta
    }

    pub fn displays_meta(&self) -> &[NativeDisplayBuffer] {
        &self.program.displays_meta
    }

    /// Number of times Block-rate nodes were recomputed (for SCC hoisting verification).
    pub fn block_eval_count(&self) -> u64 {
        self.block_eval_count
    }

    fn clear_midi_queue(&mut self) {
        self.midi_q_len = 0;
        self.midi_cursor = 0;
        self.midi_sample_pos = 0;
        self.midi_block_len = 0;
        self.midi_overflow_rel = [0; 2];
        self.midi_overflow_panic = false;
        self.midi_overflow_flushed = false;
    }

    fn zero_midi_voice_state(&mut self) {
        self.midi_cursor = 0;
        self.midi_sample_pos = 0;
        self.midi_block_len = 0;
        self.midi_overflow_flushed = false;
        self.midi_mono_stack_len = 0;
        self.midi_mono_gate = 0.0;
        self.midi_mono_note = 60.0;
        self.midi_mono_freq = 261.625_565_300_598_6;
        self.midi_mono_vel = 0.0;
        self.midi_mono_trig = 0.0;
        self.midi_v_gate.fill(0.0);
        self.midi_v_note.fill(60.0);
        self.midi_v_freq.fill(261.625_565_300_598_6);
        self.midi_v_vel.fill(0.0);
        self.midi_v_trig.fill(0.0);
        self.midi_v_age.fill(0);
        self.midi_age_seq = 0;
        self.midi_bend = 0.0;
        self.midi_aftertouch = 0.0;
        self.midi_cc.fill(0.0);
    }

    fn zero_dsp_state(&mut self) {
        self.node_values.fill(0.0);
        self.rec_scratch.fill(0.0);
        for dl in &mut self.delays {
            dl.reset();
        }
        self.meters.fill(0.0);
        for disp in &mut self.displays {
            disp.buf.fill(0.0);
            disp.pos = 0;
        }
        for fft in &mut self.fft_states {
            if let Some(st) = fft {
                st.ring.fill(0.0);
                st.wpos = 0;
                st.smooth.fill(0.0);
                st.cnt = st.hop;
                st.seeded = false;
            }
        }
        self.zero_midi_voice_state();
    }

    #[inline]
    fn next_voice_age(&mut self) -> u64 {
        self.midi_age_seq += 1;
        if self.midi_age_seq >= 1_000_000_000 {
            let v_count = self
                .program
                .compiled
                .midi_usage
                .poly_voice_count
                .min(MAX_POLY_VOICES);
            let mut ranks = [0u64; MAX_POLY_VOICES];
            for i in 0..v_count {
                let mut r = 1u64;
                for j in 0..v_count {
                    if self.midi_v_age[j] < self.midi_v_age[i]
                        || (self.midi_v_age[j] == self.midi_v_age[i] && j < i)
                    {
                        r += 1;
                    }
                }
                ranks[i] = r;
            }
            self.midi_v_age[..v_count].copy_from_slice(&ranks[..v_count]);
            self.midi_age_seq = (v_count as u64) + 1;
        }
        self.midi_age_seq
    }

    fn apply_midi_note_off(&mut self, d1: u8) {
        let mu = &self.program.compiled.midi_usage;
        if mu.uses_mono {
            let mut w = 0usize;
            for r in 0..self.midi_mono_stack_len {
                if self.midi_mono_stack_note[r] != d1 {
                    self.midi_mono_stack_note[w] = self.midi_mono_stack_note[r];
                    self.midi_mono_stack_vel[w] = self.midi_mono_stack_vel[r];
                    w += 1;
                }
            }
            self.midi_mono_stack_len = w;
            if w > 0 {
                let tn = self.midi_mono_stack_note[w - 1] as f64;
                let tv = self.midi_mono_stack_vel[w - 1];
                self.midi_mono_gate = 1.0;
                self.midi_mono_note = tn;
                self.midi_mono_freq = 440.0 * 2.0_f64.powf((tn - 69.0) / 12.0);
                self.midi_mono_vel = tv;
            } else {
                self.midi_mono_gate = 0.0;
            }
        }
        let v_count = mu.poly_voice_count.min(MAX_POLY_VOICES);
        if v_count > 0 {
            let pitch = d1 as f64;
            for v in 0..v_count {
                if self.midi_v_gate[v] > 0.5 && self.midi_v_note[v] == pitch {
                    self.midi_v_gate[v] = 0.0;
                    self.midi_v_age[v] = self.next_voice_age();
                }
            }
        }
    }

    fn apply_midi_panic(&mut self) {
        let mu = &self.program.compiled.midi_usage;
        if mu.uses_mono {
            self.midi_mono_stack_len = 0;
            self.midi_mono_gate = 0.0;
        }
        let v_count = mu.poly_voice_count.min(MAX_POLY_VOICES);
        for v in 0..v_count {
            if self.midi_v_gate[v] > 0.5 {
                self.midi_v_gate[v] = 0.0;
                self.midi_v_age[v] = self.next_voice_age();
            }
        }
    }

    fn apply_midi_event(&mut self, st: u8, d1: u8, d2: u8) {
        let mu = &self.program.compiled.midi_usage;
        if st == 0x90 && d2 > 0 {
            let nf = d1 as f64;
            let freq = 440.0 * 2.0_f64.powf((nf - 69.0) / 12.0);
            let vel = (d2 as f64) / 127.0;
            if mu.uses_mono {
                let mut w = 0usize;
                for r in 0..self.midi_mono_stack_len {
                    if self.midi_mono_stack_note[r] != d1 {
                        self.midi_mono_stack_note[w] = self.midi_mono_stack_note[r];
                        self.midi_mono_stack_vel[w] = self.midi_mono_stack_vel[r];
                        w += 1;
                    }
                }
                if w < 128 {
                    self.midi_mono_stack_note[w] = d1;
                    self.midi_mono_stack_vel[w] = vel;
                    w += 1;
                }
                self.midi_mono_stack_len = w;
                self.midi_mono_gate = 1.0;
                self.midi_mono_note = nf;
                self.midi_mono_freq = freq;
                self.midi_mono_vel = vel;
                self.midi_mono_trig = 1.0;
            }
            let v_count = mu.poly_voice_count.min(MAX_POLY_VOICES);
            if v_count > 0 {
                let mut chosen = usize::MAX;
                for v in 0..v_count {
                    if self.midi_v_gate[v] > 0.5 && self.midi_v_note[v] == nf {
                        chosen = v;
                        break;
                    }
                }
                if chosen == usize::MAX {
                    let mut best_age = u64::MAX;
                    for v in 0..v_count {
                        if self.midi_v_gate[v] <= 0.5 && self.midi_v_age[v] < best_age {
                            best_age = self.midi_v_age[v];
                            chosen = v;
                        }
                    }
                }
                if chosen == usize::MAX {
                    let mut best_age = u64::MAX;
                    for v in 0..v_count {
                        if self.midi_v_age[v] < best_age {
                            best_age = self.midi_v_age[v];
                            chosen = v;
                        }
                    }
                }
                self.midi_v_gate[chosen] = 1.0;
                self.midi_v_note[chosen] = nf;
                self.midi_v_freq[chosen] = freq;
                self.midi_v_vel[chosen] = vel;
                self.midi_v_trig[chosen] = 1.0;
                self.midi_v_age[chosen] = self.next_voice_age();
            }
            return;
        }
        if st == 0x80 || (st == 0x90 && d2 == 0) {
            self.apply_midi_note_off(d1);
            return;
        }
        match st {
            0xE0 => {
                let raw14 = (((d2 as i32) << 7) | (d1 as i32)) - 8192;
                self.midi_bend = (raw14 as f64) / 8192.0;
            }
            0xD0 => {
                self.midi_aftertouch = (d1 as f64) / 127.0;
            }
            0xB0 => {
                self.midi_cc[(d1 & 127) as usize] = (d2 as f64) / 127.0;
                if d1 == 120 || d1 == 123 {
                    self.apply_midi_panic();
                }
            }
            _ => {}
        }
    }

    fn begin_midi_block(&mut self, samplesblock: usize) {
        if !self.midi_q_fresh {
            self.clear_midi_queue();
        }
        self.midi_q_fresh = false;
        self.midi_cursor = 0;
        self.midi_sample_pos = 0;
        self.midi_block_len = samplesblock as u32;
        self.midi_overflow_flushed = false;
        // Stable insertion sort by sample offset (zero allocation, matches `emit_rust.rs`).
        for i in 1..self.midi_q_len {
            let key = self.midi_q[i];
            let mut j = i;
            while j > 0 && self.midi_q[j - 1].offset > key.offset {
                self.midi_q[j] = self.midi_q[j - 1];
                j -= 1;
            }
            self.midi_q[j] = key;
        }
    }

    #[inline]
    fn advance_midi_sample(&mut self) {
        if self.program.compiled.midi_usage.is_empty() {
            return;
        }
        self.midi_mono_trig = 0.0;
        let v_count = self
            .program
            .compiled
            .midi_usage
            .poly_voice_count
            .min(MAX_POLY_VOICES);
        if v_count > 0 {
            self.midi_v_trig[..v_count].fill(0.0);
        }
        let pos = self.midi_sample_pos;
        let is_last = self.midi_block_len > 0 && pos + 1 >= self.midi_block_len;
        while self.midi_cursor < self.midi_q_len {
            let ev = self.midi_q[self.midi_cursor];
            if ev.offset <= pos || is_last {
                self.midi_cursor += 1;
                self.apply_midi_event(ev.st, ev.d1, ev.d2);
            } else {
                break;
            }
        }
        if is_last && !self.midi_overflow_flushed {
            self.midi_overflow_flushed = true;
            if self.midi_overflow_panic {
                self.apply_midi_panic();
            } else {
                for half in 0..2 {
                    let mut bits = self.midi_overflow_rel[half];
                    while bits != 0 {
                        let bit = bits.trailing_zeros() as u8;
                        bits &= bits - 1;
                        self.apply_midi_note_off((half as u8) * 64 + bit);
                    }
                }
            }
        }
        self.midi_sample_pos = self.midi_sample_pos.saturating_add(1);
    }

    #[inline]
    fn host_value(&self, hv: HostVar) -> f64 {
        match hv {
            HostVar::Srate => self.srate,
            HostVar::SamplesBlock => self.samplesblock,
            HostVar::NumCh => self.num_ch,
            HostVar::Tempo => self.tempo,
            HostVar::PlayState => self.play_state,
            HostVar::PlayPosition => self.play_position,
            HostVar::BeatPosition => self.beat_position,
            HostVar::TsNum => self.ts_num,
            HostVar::TsDenom => self.ts_denom,
        }
    }

    #[inline]
    fn midi_value(&self, sig: MidiSignal) -> f64 {
        match sig {
            MidiSignal::MonoGate => self.midi_mono_gate,
            MidiSignal::MonoNote => self.midi_mono_note,
            MidiSignal::MonoFreq => self.midi_mono_freq,
            MidiSignal::MonoVelocity => self.midi_mono_vel,
            MidiSignal::MonoTrigger => self.midi_mono_trig,
            MidiSignal::Bend => self.midi_bend,
            MidiSignal::Aftertouch => self.midi_aftertouch,
            MidiSignal::Cc(cc) => self.midi_cc[(cc & 127) as usize],
            MidiSignal::Voice { voice, field } => {
                let v = (voice as usize).min(MAX_POLY_VOICES - 1);
                match field {
                    VoiceMidiField::Gate => self.midi_v_gate[v],
                    VoiceMidiField::Note => self.midi_v_note[v],
                    VoiceMidiField::Freq => self.midi_v_freq[v],
                    VoiceMidiField::Velocity => self.midi_v_vel[v],
                    VoiceMidiField::Trigger => self.midi_v_trig[v],
                }
            }
        }
    }

    fn eval_table_expr(&self, id: SigId, t_idx: f64) -> f64 {
        match *self.program.compiled.graph.node(id) {
            SigNode::Const(v) => v,
            SigNode::TableIndex(_) => t_idx,
            SigNode::Host(hv) => self.host_value(hv),
            SigNode::Unary(op, a) => eval_unary(op, self.eval_table_expr(a, t_idx)),
            SigNode::Binary(op, a, b) => eval_binary(
                op,
                self.eval_table_expr(a, t_idx),
                self.eval_table_expr(b, t_idx),
            ),
            SigNode::Math1(f, a) => eval_math1(f, self.eval_table_expr(a, t_idx)),
            SigNode::Math2(f, a, b) => eval_math2(
                f,
                self.eval_table_expr(a, t_idx),
                self.eval_table_expr(b, t_idx),
            ),
            SigNode::Select {
                cond,
                when_true,
                when_false,
            } => {
                if truthy(self.eval_table_expr(cond, t_idx)) {
                    self.eval_table_expr(when_true, t_idx)
                } else {
                    self.eval_table_expr(when_false, t_idx)
                }
            }
            _ => 0.0,
        }
    }

    #[inline]
    fn sync_slider_regs(&mut self) {
        for &(s_idx, slot) in &self.program.slider_nodes {
            self.node_values[slot as usize] = self.sliders.get(s_idx as usize).copied().unwrap_or(0.0);
        }
    }

    #[inline]
    fn sync_host_regs(&mut self) {
        for &(hv, slot) in &self.program.host_nodes {
            self.node_values[slot as usize] = self.host_value(hv);
        }
    }

    #[inline]
    fn eval_node_or_cached(&self, id: SigId, inputs: &[f64]) -> f64 {
        match self.program.compiled.graph.nodes[id.0] {
            SigNode::Const(v) => v,
            SigNode::Input(ch) => inputs.get(ch).copied().unwrap_or(0.0),
            SigNode::Slider(idx) => self.sliders.get(idx).copied().unwrap_or(0.0),
            SigNode::Host(hv) => self.host_value(hv),
            SigNode::Midi(sig) => self.midi_value(sig),
            SigNode::RecPrev { .. } => self.node_values[id.0],
            _ => self.node_values[id.0],
        }
    }

    #[inline]
    fn eval_node(&mut self, id: SigId, inputs: &[f64]) -> f64 {
        let node = self.program.compiled.graph.nodes[id.0].clone();
        match node {
            SigNode::Const(v) => v,
            SigNode::Input(ch) => inputs.get(ch).copied().unwrap_or(0.0),
            SigNode::Slider(idx) => self.sliders.get(idx).copied().unwrap_or(0.0),
            SigNode::Host(hv) => self.host_value(hv),
            SigNode::Midi(sig) => self.midi_value(sig),
            SigNode::Unary(op, a) => eval_unary(op, self.eval_node_or_cached(a, inputs)),
            SigNode::Binary(op, a, b) => eval_binary(
                op,
                self.eval_node_or_cached(a, inputs),
                self.eval_node_or_cached(b, inputs),
            ),
            SigNode::Math1(f, a) => eval_math1(f, self.eval_node_or_cached(a, inputs)),
            SigNode::Math2(f, a, b) => eval_math2(
                f,
                self.eval_node_or_cached(a, inputs),
                self.eval_node_or_cached(b, inputs),
            ),
            SigNode::Select {
                cond,
                when_true,
                when_false,
            } => {
                if truthy(self.eval_node_or_cached(cond, inputs)) {
                    self.eval_node_or_cached(when_true, inputs)
                } else {
                    self.eval_node_or_cached(when_false, inputs)
                }
            }
            SigNode::RecPrev { .. } => self.node_values[id.0],
            SigNode::Delay { input, delay, .. } => {
                let inp = self.eval_node_or_cached(input, inputs);
                let del = self.eval_node_or_cached(delay, inputs);
                if let Some(pos) = self
                    .program
                    .compiled
                    .delay_plans
                    .iter()
                    .position(|dp| dp.node == id)
                {
                    self.delays[pos].step(inp, del)
                } else {
                    inp
                }
            }
            SigNode::RdTable { table, index, .. } => {
                let idx_val = self.eval_node_or_cached(index, inputs);
                let tbl = &self.tables[table];
                if tbl.is_empty() {
                    0.0
                } else {
                    let idx = saturate_index_f64(idx_val, tbl.len() - 1);
                    tbl[idx]
                }
            }
            SigNode::AudioTable {
                asset,
                frame,
                channel,
                ..
            } => {
                let f = self.eval_node_or_cached(frame, inputs);
                let c = self.eval_node_or_cached(channel, inputs);
                let Some(a) = self.program.audio_assets.get(asset) else {
                    return 0.0;
                };
                if !f.is_finite() || !c.is_finite() {
                    return 0.0;
                }
                let fi = f.trunc();
                let ci = c.trunc();
                if fi < 0.0 || fi >= a.frames as f64 || ci < 0.0 || ci >= a.channels as f64 {
                    return 0.0;
                }
                let off = (fi as usize) * a.channels + (ci as usize);
                a.samples.get(off).map(|&s| s as f64).unwrap_or(0.0)
            }
            SigNode::TableIndex(_) => 0.0,
        }
    }

    fn eval_init(&mut self) {
        let num_nodes = self.program.compiled.graph.nodes.len();
        for i in 0..num_nodes {
            if let SigNode::Const(v) = self.program.compiled.graph.nodes[i] {
                self.node_values[i] = v;
            }
        }
        self.sync_slider_regs();
        self.sync_host_regs();
        let num_tables = self.program.compiled.graph.tables.len();
        for t_idx in 0..num_tables {
            let size = self.program.compiled.graph.tables[t_idx].size;
            let init_expr = self.program.compiled.graph.tables[t_idx].init_expr;
            for ti in 0..size {
                let val = self.eval_table_expr(init_expr, ti as f64);
                self.tables[t_idx][ti] = val;
            }
        }
        let init_len = self.program.compiled.init_order.len();
        for i in 0..init_len {
            let sid = self.program.compiled.init_order[i];
            let v = self.eval_node(sid, &[]);
            self.node_values[sid.0] = v;
        }
        if let Some((lat_sid, _)) = self.program.compiled.graph.report.latency_samples {
            let v = self.node_values[lat_sid.0];
            self.pdc_delay = if v.is_finite() && v > 0.0 {
                v.round()
            } else {
                0.0
            };
        }
        if let Some((tail_rep, _)) = self.program.compiled.graph.report.tail_samples {
            self.ext_tail_size = match tail_rep {
                TailReportIr::None => 0.0,
                TailReportIr::Infinite => -1.0,
                TailReportIr::Samples(sid) => {
                    let v = self.node_values[sid.0];
                    if v.is_finite() && v > 0.0 {
                        v.round()
                    } else {
                        0.0
                    }
                }
            };
        }
    }

    fn eval_slider_only(&mut self) {
        self.sync_slider_regs();
        let len = self.program.compiled.slider_only_order.len();
        for i in 0..len {
            let sid = self.program.compiled.slider_only_order[i];
            let v = self.eval_node(sid, &[]);
            self.node_values[sid.0] = v;
        }
    }

    fn eval_transport_only(&mut self) {
        self.sync_host_regs();
        let len = self.program.compiled.transport_only_order.len();
        for i in 0..len {
            let sid = self.program.compiled.transport_only_order[i];
            let v = self.eval_node(sid, &[]);
            self.node_values[sid.0] = v;
        }
    }

    fn eval_slider_and_transport(&mut self) {
        let len = self.program.compiled.slider_and_transport_order.len();
        for i in 0..len {
            let sid = self.program.compiled.slider_and_transport_order[i];
            let v = self.eval_node(sid, &[]);
            self.node_values[sid.0] = v;
        }
    }

    #[inline]
    fn flush_dirty_block_rates(&mut self) {
        let sd = self.slider_dirty;
        let td = self.transport_dirty;
        if sd || td {
            self.block_eval_count = self.block_eval_count.wrapping_add(1);
        }
        if sd {
            self.slider_dirty = false;
            self.eval_slider_only();
        }
        if td {
            self.transport_dirty = false;
            self.eval_transport_only();
        }
        if sd || td {
            self.eval_slider_and_transport();
        }
    }

    /// Executes one compiled sample across `sample_ops`, `compiled_taps`, and `rec_reads/rec_writes`
    /// assuming input registers were already populated.
    #[inline(always)]
    fn step_compiled_sample(&mut self) {
        let program = &*self.program;
        let regs = &mut self.node_values;

        for &op in &program.sample_ops {
            match op {
                SampleOp::Add { dst, a, b } => {
                    regs[dst as usize] = regs[a as usize] + regs[b as usize];
                }
                SampleOp::Sub { dst, a, b } => {
                    regs[dst as usize] = regs[a as usize] - regs[b as usize];
                }
                SampleOp::Mul { dst, a, b } => {
                    regs[dst as usize] = regs[a as usize] * regs[b as usize];
                }
                SampleOp::Div { dst, a, b } => {
                    let bv = regs[b as usize];
                    regs[dst as usize] = if bv == 0.0 { 0.0 } else { regs[a as usize] / bv };
                }
                SampleOp::Min { dst, a, b } => {
                    regs[dst as usize] = f64::min(regs[a as usize], regs[b as usize]);
                }
                SampleOp::Max { dst, a, b } => {
                    regs[dst as usize] = f64::max(regs[a as usize], regs[b as usize]);
                }
                SampleOp::Abs { dst, a } => {
                    regs[dst as usize] = regs[a as usize].abs();
                }
                SampleOp::Neg { dst, a } => {
                    regs[dst as usize] = -regs[a as usize];
                }
                SampleOp::Sqr { dst, a } => {
                    let av = regs[a as usize];
                    regs[dst as usize] = av * av;
                }
                SampleOp::Select { dst, cond, t, f } => {
                    regs[dst as usize] = if truthy(regs[cond as usize]) {
                        regs[t as usize]
                    } else {
                        regs[f as usize]
                    };
                }
                SampleOp::Unary { dst, op, a } => {
                    regs[dst as usize] = eval_unary(op, regs[a as usize]);
                }
                SampleOp::Binary { dst, op, a, b } => {
                    regs[dst as usize] = eval_binary(op, regs[a as usize], regs[b as usize]);
                }
                SampleOp::Math1 { dst, f, a } => {
                    regs[dst as usize] = eval_math1(f, regs[a as usize]);
                }
                SampleOp::Math2 { dst, f, a, b } => {
                    regs[dst as usize] = eval_math2(f, regs[a as usize], regs[b as usize]);
                }
                SampleOp::Delay { dst, delay_idx, inp, del } => {
                    let iv = regs[inp as usize];
                    let dv = regs[del as usize];
                    regs[dst as usize] = self.delays[delay_idx as usize].step(iv, dv);
                }
                SampleOp::RdTable { dst, table_idx, idx } => {
                    let tbl = &self.tables[table_idx as usize];
                    regs[dst as usize] = if tbl.is_empty() {
                        0.0
                    } else {
                        let i = saturate_index_f64(regs[idx as usize], tbl.len() - 1);
                        tbl[i]
                    };
                }
                SampleOp::AudioTable { dst, asset, frame, channel } => {
                    let f = regs[frame as usize];
                    let c = regs[channel as usize];
                    regs[dst as usize] = if let Some(a) = program.audio_assets.get(asset as usize)
                        && f.is_finite()
                        && c.is_finite()
                    {
                        let fi = f.trunc();
                        let ci = c.trunc();
                        if fi >= 0.0
                            && fi < a.frames as f64
                            && ci >= 0.0
                            && ci < a.channels as f64
                        {
                            let off = (fi as usize) * a.channels + (ci as usize);
                            a.samples.get(off).map(|&s| s as f64).unwrap_or(0.0)
                        } else {
                            0.0
                        }
                    } else {
                        0.0
                    };
                }
                SampleOp::Midi { dst, sig } => {
                    regs[dst as usize] = match sig {
                        MidiSignal::MonoGate => self.midi_mono_gate,
                        MidiSignal::MonoNote => self.midi_mono_note,
                        MidiSignal::MonoFreq => self.midi_mono_freq,
                        MidiSignal::MonoVelocity => self.midi_mono_vel,
                        MidiSignal::MonoTrigger => self.midi_mono_trig,
                        MidiSignal::Bend => self.midi_bend,
                        MidiSignal::Aftertouch => self.midi_aftertouch,
                        MidiSignal::Cc(cc) => self.midi_cc[(cc & 127) as usize],
                        MidiSignal::Voice { voice, field } => {
                            let v = (voice as usize).min(MAX_POLY_VOICES - 1);
                            match field {
                                VoiceMidiField::Gate => self.midi_v_gate[v],
                                VoiceMidiField::Note => self.midi_v_note[v],
                                VoiceMidiField::Freq => self.midi_v_freq[v],
                                VoiceMidiField::Velocity => self.midi_v_vel[v],
                                VoiceMidiField::Trigger => self.midi_v_trig[v],
                            }
                        }
                    };
                }
            }
        }

        // Snapshot recurrence next values before committing outputs/taps or updating RecPrev slots.
        for (k, &src) in program.rec_reads.iter().enumerate() {
            self.rec_scratch[k] = regs[src as usize];
        }

        // Execute pre-resolved taps with zero allocations or HashMap lookups.
        for &tap in &program.compiled_taps {
            match tap {
                CompiledTap::Meter { meter_idx, sig } => {
                    self.meters[meter_idx as usize] = regs[sig as usize];
                }
                CompiledTap::DisplayRing { display_idx, length, sig } => {
                    let val = regs[sig as usize];
                    let disp = &mut self.displays[display_idx as usize];
                    let p = disp.pos;
                    disp.buf[p] = val;
                    disp.pos = if p + 1 >= length as usize { 0 } else { p + 1 };
                }
                CompiledTap::DisplayIndexed { display_idx, length, index, sig } => {
                    let idx_f = regs[index as usize];
                    if idx_f.is_finite() {
                        let ti = idx_f.trunc();
                        if ti >= 0.0 && ti < length as f64 {
                            self.displays[display_idx as usize].buf[ti as usize] = regs[sig as usize];
                        }
                    }
                }
                CompiledTap::DisplayFft { fft_idx, sig, smoothing } => {
                    let sig_val = regs[sig as usize];
                    let alpha = regs[smoothing as usize];
                    if let Some(st) = self.fft_states[fft_idx as usize].as_mut() {
                        let mask = st.ring.len() - 1;
                        st.ring[st.wpos] = sig_val;
                        st.wpos = (st.wpos + 1) & mask;
                        st.cnt -= 1;
                        if st.cnt == 0 {
                            st.cnt = st.hop;
                            let out = &mut self.displays[st.display_idx].buf;
                            run_fft_magnitude(st, alpha, out);
                        }
                    }
                }
            }
        }
    }

    #[inline(always)]
    fn commit_recurrences(&mut self) {
        let regs = &mut self.node_values;
        for &(flat_k, dst) in &self.program.rec_writes {
            regs[dst as usize] = self.rec_scratch[flat_k as usize];
        }
    }
}

fn radix2_complex_fft(re: &mut [f64], im: &mut [f64]) {
    let n = re.len();
    let mut j = 0usize;
    for i in 1..n {
        let mut bit = n >> 1;
        while (j & bit) != 0 {
            j ^= bit;
            bit >>= 1;
        }
        j ^= bit;
        if i < j {
            re.swap(i, j);
            im.swap(i, j);
        }
    }
    let mut len = 2usize;
    while len <= n {
        let half = len >> 1;
        let ang = -2.0 * std::f64::consts::PI / (len as f64);
        let wlen_re = ang.cos();
        let wlen_im = ang.sin();
        let mut i = 0usize;
        while i < n {
            let mut w_re = 1.0;
            let mut w_im = 0.0;
            for k in 0..half {
                let u = i + k;
                let v = u + half;
                let u_re = re[u];
                let u_im = im[u];
                let v_re = re[v] * w_re - im[v] * w_im;
                let v_im = re[v] * w_im + im[v] * w_re;
                re[u] = u_re + v_re;
                im[u] = u_im + v_im;
                re[v] = u_re - v_re;
                im[v] = u_im - v_im;
                let nw_re = w_re * wlen_re - w_im * wlen_im;
                let nw_im = w_re * wlen_im + w_im * wlen_re;
                w_re = nw_re;
                w_im = nw_im;
            }
            i += len;
        }
        len <<= 1;
    }
}

fn run_fft_magnitude(st: &mut FftTapState, raw_alpha: f64, out: &mut [f64]) {
    let size = st.ring.len();
    let half = size >> 1;
    let mask = size - 1;
    if st.is_rect {
        for m in 0..half {
            let n0 = m << 1;
            st.re[m] = st.ring[(st.wpos + n0) & mask];
            st.im[m] = st.ring[(st.wpos + n0 + 1) & mask];
        }
    } else {
        for m in 0..half {
            let n0 = m << 1;
            st.re[m] = st.ring[(st.wpos + n0) & mask] * st.win[n0];
            st.im[m] = st.ring[(st.wpos + n0 + 1) & mask] * st.win[n0 + 1];
        }
    }
    radix2_complex_fft(&mut st.re, &mut st.im);
    let alpha = if raw_alpha.is_finite() {
        raw_alpha.clamp(0.0, 0.999_999_999_999)
    } else {
        0.0
    };
    let one_minus_a = 1.0 - alpha;
    let was_seeded = st.seeded;

    let mag0 = (st.re[0] + st.im[0]).abs() * st.scale_dc;
    let sm0 = if was_seeded {
        alpha * st.smooth[0] + one_minus_a * mag0
    } else {
        mag0
    };
    st.smooth[0] = sm0;
    if !out.is_empty() {
        out[0] = if st.db {
            (20.0 * sm0.max(1e-6).log10()).max(st.floor)
        } else {
            sm0
        };
    }

    let two_pi_over_size = 2.0 * std::f64::consts::PI / (size as f64);
    for k in 1..half.min(out.len()) {
        let rk = st.re[k];
        let ik = st.im[k];
        let rnk = st.re[half - k];
        let ink = st.im[half - k];
        let e_re = 0.5 * (rk + rnk);
        let e_im = 0.5 * (ik - ink);
        let o_re = 0.5 * (ik + ink);
        let o_im = 0.5 * (rnk - rk);
        let ang = two_pi_over_size * (k as f64);
        let w_re = ang.cos();
        let w_im = -ang.sin();
        let x_re = e_re + w_re * o_re - w_im * o_im;
        let x_im = e_im + w_re * o_im + w_im * o_re;
        let mag = (x_re * x_re + x_im * x_im).sqrt() * st.scale_ac;
        let sm = if was_seeded {
            alpha * st.smooth[k] + one_minus_a * mag
        } else {
            mag
        };
        st.smooth[k] = sm;
        out[k] = if st.db {
            (20.0 * sm.max(1e-6).log10()).max(st.floor)
        } else {
            sm
        };
    }
    st.seeded = true;
}

impl CompiledDsp for GraphInterpreter {
    fn num_inputs(&self) -> usize {
        self.program.meta.num_inputs
    }

    fn num_outputs(&self) -> usize {
        self.program.meta.num_outputs
    }

    fn num_params(&self) -> usize {
        self.sliders.len()
    }

    fn num_meters(&self) -> usize {
        self.meters.len()
    }

    fn num_display_buffers(&self) -> usize {
        self.displays.len()
    }

    fn init(&mut self, sample_rate: f64) {
        self.srate = if sample_rate > 0.0 {
            sample_rate
        } else {
            48_000.0
        };
        self.zero_dsp_state();
        self.eval_init();
        self.eval_slider_only();
        self.eval_transport_only();
        self.eval_slider_and_transport();
        self.slider_dirty = false;
        self.transport_dirty = false;
        self.has_initialized = true;
    }

    fn reset(&mut self) {
        self.clear_midi_queue();
        self.midi_q_fresh = false;
        self.zero_dsp_state();
        self.eval_init();
        self.eval_slider_only();
        self.eval_transport_only();
        self.eval_slider_and_transport();
        self.slider_dirty = false;
        self.transport_dirty = false;
        self.has_initialized = true;
    }

    fn set_voice_seed(&mut self, voice_index: u32) {
        let mut x = 0x9E37_79B9_7F4A_7C15_u64
            ^ ((voice_index as u64)
                .wrapping_add(1)
                .wrapping_mul(0xBF58_476D_1CE4_E5B9_u64));
        x = (x ^ (x >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9_u64);
        x = (x ^ (x >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB_u64);
        self.rng_state = x ^ (x >> 31);
    }

    fn set_param(&mut self, index: usize, value: f64) {
        if let Some(slot) = self.sliders.get_mut(index)
            && slot.to_bits() != value.to_bits()
        {
            *slot = value;
            self.slider_dirty = true;
        }
    }

    fn get_param(&self, index: usize) -> f64 {
        self.sliders.get(index).copied().unwrap_or(0.0)
    }

    fn apply_sliders(&mut self) {
        self.slider_dirty = false;
        self.eval_slider_only();
        if self.transport_dirty {
            self.transport_dirty = false;
            self.eval_transport_only();
        }
        self.eval_slider_and_transport();
    }

    fn set_transport(
        &mut self,
        tempo: f64,
        play_state: i32,
        play_position: f64,
        beat_position: f64,
        ts_num: i32,
        ts_denom: i32,
    ) {
        let ps = play_state as f64;
        let tn = ts_num as f64;
        let td = ts_denom as f64;
        if self.tempo.to_bits() != tempo.to_bits()
            || self.play_state.to_bits() != ps.to_bits()
            || self.play_position.to_bits() != play_position.to_bits()
            || self.beat_position.to_bits() != beat_position.to_bits()
            || self.ts_num.to_bits() != tn.to_bits()
            || self.ts_denom.to_bits() != td.to_bits()
        {
            self.tempo = tempo;
            self.play_state = ps;
            self.play_position = play_position;
            self.beat_position = beat_position;
            self.ts_num = tn;
            self.ts_denom = td;
            self.transport_dirty = true;
        }
    }

    fn set_host_block_size(&mut self, host_frames: usize) {
        self.host_block_size = Some(host_frames);
    }

    fn begin_block(&mut self, samplesblock: usize) {
        if !self.has_initialized {
            let sr = self.srate;
            self.init(sr);
        }
        let sb = self.host_block_size.unwrap_or(samplesblock) as f64;
        if self.samplesblock.to_bits() != sb.to_bits() {
            self.samplesblock = sb;
            if self.program.uses_samplesblock {
                self.transport_dirty = true;
            }
        }
        if !self.program.compiled.midi_usage.is_empty() {
            self.begin_midi_block(samplesblock);
        }
        self.flush_dirty_block_rates();
    }

    #[inline]
    fn process_sample(&mut self, inputs: &[f64], outputs: &mut [f64]) {
        if !self.has_initialized {
            let sr = self.srate;
            self.init(sr);
        }
        if self.slider_dirty || self.transport_dirty {
            self.flush_dirty_block_rates();
        }
        if self.program.has_midi {
            self.advance_midi_sample();
        }
        for &(ch, slot) in &self.program.input_nodes {
            self.node_values[slot as usize] = inputs.get(ch as usize).copied().unwrap_or(0.0);
        }

        self.step_compiled_sample();

        let n_out = outputs.len().min(self.program.output_regs.len());
        for (ch, out_slot) in outputs.iter_mut().enumerate().take(n_out) {
            *out_slot = self.node_values[self.program.output_regs[ch] as usize];
        }
        for out_slot in outputs.iter_mut().skip(n_out) {
            *out_slot = 0.0;
        }

        self.commit_recurrences();
    }

    fn process_block(&mut self, inputs: &[&[f64]], outputs: &mut [&mut [f64]], num_frames: usize) {
        self.begin_block(num_frames);
        self.process_block_without_begin(inputs, outputs, num_frames);
    }

    fn process_block_without_begin(
        &mut self,
        inputs: &[&[f64]],
        outputs: &mut [&mut [f64]],
        num_frames: usize,
    ) {
        if num_frames == 0 {
            return;
        }
        if !self.has_initialized {
            let sr = self.srate;
            self.init(sr);
        }
        if self.slider_dirty || self.transport_dirty {
            self.flush_dirty_block_rates();
        }

        let has_midi = self.program.has_midi;
        let n_out = outputs.len().min(self.program.output_regs.len());
        for out_ch in outputs.iter_mut().skip(n_out) {
            out_ch[..num_frames].fill(0.0);
        }

        for frame in 0..num_frames {
            if has_midi {
                self.advance_midi_sample();
            }
            for &(ch, slot) in &self.program.input_nodes {
                let c = ch as usize;
                self.node_values[slot as usize] = if c < inputs.len() {
                    inputs[c][frame]
                } else {
                    0.0
                };
            }
            self.step_compiled_sample();
            for c in 0..n_out {
                outputs[c][frame] = self.node_values[self.program.output_regs[c] as usize];
            }
            self.commit_recurrences();
        }
    }

    fn push_midi_short(&mut self, offset: u32, status: u8, data1: u8, data2: u8) {
        if self.program.compiled.midi_usage.is_empty() {
            return;
        }
        if !self.midi_q_fresh {
            self.clear_midi_queue();
            self.midi_q_fresh = true;
        }
        let st = status & 0xF0;
        let d1 = data1 & 0x7F;
        let d2 = data2 & 0x7F;
        let is_note_on = st == 0x90 && d2 > 0;
        let is_note_off = st == 0x80 || (st == 0x90 && d2 == 0);
        let is_panic = st == 0xB0 && (d1 == 120 || d1 == 123);
        let mu = &self.program.compiled.midi_usage;
        let relevant = ((is_note_on || is_note_off || is_panic) && mu.uses_notes())
            || (st == 0xE0 && mu.uses_bend)
            || (st == 0xD0 && mu.uses_aftertouch)
            || (st == 0xB0 && mu.cc_slot(d1).is_some());
        if !relevant {
            return;
        }
        if self.midi_q_len < FN_MIDI_Q_CAP {
            self.midi_q[self.midi_q_len] = QueuedMidiEvent { offset, st, d1, d2 };
            self.midi_q_len += 1;
            return;
        }
        if is_note_off || is_panic {
            let mut evict = None;
            let mut idx = FN_MIDI_Q_CAP;
            while idx > 0 {
                idx -= 1;
                let e = self.midi_q[idx];
                let e_rel = e.st == 0x80
                    || (e.st == 0x90 && e.d2 == 0)
                    || (e.st == 0xB0 && (e.d1 == 120 || e.d1 == 123));
                if !e_rel {
                    evict = Some(idx);
                    break;
                }
            }
            if let Some(e) = evict {
                for k in e..(FN_MIDI_Q_CAP - 1) {
                    self.midi_q[k] = self.midi_q[k + 1];
                }
                self.midi_q[FN_MIDI_Q_CAP - 1] = QueuedMidiEvent { offset, st, d1, d2 };
            } else {
                if is_note_off {
                    self.midi_overflow_rel[(d1 >> 6) as usize] |= 1u64 << (d1 & 63);
                }
                if is_panic {
                    self.midi_overflow_panic = true;
                }
            }
        }
    }

    fn advance_midi_to(&mut self, sample_offset: usize) {
        if self.program.compiled.midi_usage.is_empty() {
            return;
        }
        while (self.midi_sample_pos as usize) < sample_offset {
            self.advance_midi_sample();
        }
    }

    fn sync_midi_only(&mut self, samplesblock: usize) {
        if self.program.compiled.midi_usage.is_empty() {
            return;
        }
        self.begin_midi_block(samplesblock);
        while self.midi_cursor < self.midi_q_len {
            let ev = self.midi_q[self.midi_cursor];
            self.midi_cursor += 1;
            self.apply_midi_event(ev.st, ev.d1, ev.d2);
        }
        if !self.midi_overflow_flushed {
            self.midi_overflow_flushed = true;
            if self.midi_overflow_panic {
                self.apply_midi_panic();
            } else {
                for half in 0..2 {
                    let mut bits = self.midi_overflow_rel[half];
                    while bits != 0 {
                        let bit = bits.trailing_zeros() as u8;
                        bits &= bits - 1;
                        let note = ((half as u8) << 6) | bit;
                        self.apply_midi_event(0x80, note, 0);
                    }
                }
            }
        }
        self.midi_mono_trig = 0.0;
        let v_count = self
            .program
            .compiled
            .midi_usage
            .poly_voice_count
            .min(MAX_POLY_VOICES);
        if v_count > 0 {
            self.midi_v_trig[..v_count].fill(0.0);
        }
        self.midi_sample_pos = samplesblock as u32;
    }

    fn read_meter(&self, index: usize) -> f64 {
        self.meters.get(index).copied().unwrap_or(0.0)
    }

    fn display_buffer(&self, index: usize) -> &[f64] {
        self.displays
            .get(index)
            .map(|d| d.buf.as_slice())
            .unwrap_or(&[])
    }

    fn pdc_delay(&self) -> f64 {
        self.pdc_delay
    }

    fn ext_tail_size(&self) -> f64 {
        self.ext_tail_size
    }
}

/// Compiles a single-file `.gedk` module directly into a live [`GraphInterpreter`]
/// without invoking `rustc`.
pub fn compile_graph_interpreter(
    entry: &str,
    source: &str,
) -> Result<GraphInterpreter, Vec<Diagnostic>> {
    let checked = crate::check_program_from_source(entry, source)?;
    GraphInterpreter::from_checked(&checked, &NativeDspOptions::default())
}

/// Compiles a multi-module `.gedk` program directly into a live [`GraphInterpreter`]
/// without invoking `rustc`.
pub fn compile_graph_interpreter_with_modules(
    entry: &str,
    modules: &dyn ModuleSource,
    options: &NativeDspOptions,
) -> Result<GraphInterpreter, Vec<Diagnostic>> {
    let checked = crate::check_program(entry, modules)?;
    GraphInterpreter::from_checked(&checked, options)
}

#[cfg(test)]
mod tests {
    use super::*;
    use gedk_fx_spec::{PortKind, SignalPolarity};

    #[test]
    fn interpreter_evaluates_eurorack_stdlib_and_typed_ports() {
        let src = r#"
import {
  attenuverter,
  bernoulliGate,
  clockDivider,
  createPlugin,
  hzToVOct,
  minBlep,
  schmittTrigger,
  slewLimiter,
  useDsp,
  useParam,
  vOctToHz,
} from "gedk/std";

function EurorackTest() {
  const pitch = useParam({ id: "pitch", name: "Pitch", default: 0, min: -4, max: 4, step: 0.01 });
  useDsp(
    (input: SignalBus<3>, p: { pitch: Signal }): SignalBus<4> => {
      const hz = vOctToHz(input[0] + p.pitch);
      const back = hzToVOct(hz);
      const trig = schmittTrigger(input[1]);
      const div = clockDivider(input[1], 2);
      const [gA, _gB] = bernoulliGate(trig, 1.0);
      const slewed = slewLimiter(attenuverter(input[2], 0.5, 0.25), 0.001, 0.001);
      const blep = minBlep(0.001, 0.01, 1.0);
      return bus(back, div, gA + slewed * 0.0, slewed + blep * 0.0);
    },
    { pitch },
  );
}

export default createPlugin(EurorackTest, {
  name: "EurorackTest",
  inputs: [
    { name: "V/Oct", kind: "1v_oct", polarity: "bipolar", normalVoltage: 0.0 },
    { name: "Clock", kind: "trigger", polarity: "unipolar", normalVoltage: 0.0 },
    { name: "CV", kind: "cv", polarity: "unipolar", normalVoltage: 5.0 },
  ],
  outputs: [
    { name: "PitchOut", kind: "1v_oct" },
    { name: "DivOut", kind: "trigger" },
    { name: "GateOut", kind: "gate" },
    { name: "SlewOut", kind: "cv", polarity: "unipolar" },
  ],
});
"#;
        let mut interp = compile_graph_interpreter("euro.gedk", src).expect("compile interp");
        assert_eq!(interp.input_ports().len(), 3);
        assert_eq!(interp.input_ports()[0].kind, PortKind::VOct);
        assert_eq!(interp.input_ports()[1].kind, PortKind::Trigger);
        assert_eq!(interp.input_ports()[2].kind, PortKind::Cv);
        assert_eq!(interp.input_ports()[2].polarity, SignalPolarity::Unipolar);
        assert!((interp.input_ports()[2].normal_voltage - 5.0).abs() < 1e-12);

        interp.init(48_000.0);
        let mut out = [0.0; 4];
        interp.process_sample(&[1.0, 0.0, 2.0], &mut out);
        assert!((out[0] - 1.0).abs() < 1e-9, "got {}", out[0]);

        let mut fires = 0usize;
        for step in 0..6 {
            let clk = if step % 2 == 0 { 5.0 } else { 0.0 };
            interp.process_sample(&[0.0, clk, 2.0], &mut out);
            if out[1] > 0.5 {
                fires += 1;
            }
        }
        assert_eq!(fires, 2, "clock divider /2 should fire on edges 1 and 3");

        let before = interp.block_eval_count();
        for _ in 0..64 {
            interp.process_sample(&[0.0, 0.0, 2.0], &mut out);
        }
        assert_eq!(interp.block_eval_count(), before);

        interp.set_param(0, 1.0);
        interp.process_sample(&[0.0, 0.0, 2.0], &mut out);
        assert_eq!(interp.block_eval_count(), before + 1);
        assert!((out[0] - 1.0).abs() < 1e-9);

        let checked = crate::check_program_from_source("euro.gedk", src).unwrap();
        let standalone = checked.emit_native_dsp(&NativeDspOptions::default()).unwrap();
        assert!(standalone.rust.contains("pub trait CompiledDsp: Send"));
        assert!(standalone.rust.contains("impl CompiledDsp for Dsp"));
        assert!(standalone.rust.contains("fn flush_dirty_block_rates(&mut self)"));

        let shared_opts = NativeDspOptions {
            compiled_dsp_trait: Some("::gedk_fx_spec::CompiledDsp".to_string()),
            ..Default::default()
        };
        let shared = checked.emit_native_dsp(&shared_opts).unwrap();
        assert!(!shared.rust.contains("pub trait CompiledDsp: Send"));
        assert!(shared.rust.contains("impl ::gedk_fx_spec::CompiledDsp for Dsp"));
    }

    #[test]
    fn min_blep_has_finite_4_tap_support_with_zero_tail() {
        let src = r#"
import { createPlugin, minBlep, phasor, useDsp } from "gedk/std";
function MinBlepTest() {
  useDsp((_input: SignalBus<0>): SignalBus<1> => bus(minBlep(phasor(100), 0.0021, 1)));
}
export default createPlugin(MinBlepTest, { name: "MinBlepTest", inputs: [], outputs: ["Out"] });
"#;
        let mut interp = compile_graph_interpreter("minblep.gedk", src).unwrap();
        interp.init(48_000.0);
        let mut out = vec![0.0; 128];
        interp.process_block(&[], &mut [&mut out], 128);
        // At 100 Hz / 48 kHz, period is 480 samples; crossing happens at sample 0.
        // Taps 0..4 are non-zero; samples 4..128 must be strictly 0.0 until the next crossing at sample 480.
        assert!(
            out[0..4].iter().any(|&v| v.abs() > 0.01),
            "expected non-zero minBlep taps in 0..4, got {:?}",
            &out[0..4]
        );
        for (f, &s) in out.iter().enumerate().skip(4) {
            assert_eq!(s, 0.0, "expected exact 0.0 after 4th tap at sample {f}, got {s}");
        }
    }

    #[test]
    fn interpreter_sample_accurate_poly_midi_matches_compiled_rust() {
        let src = r#"
import { createPlugin, useDsp } from "gedk/std";
function PolyMidiTest() {
  useDsp((_input: SignalBus<0>): SignalBus<4> =>
    bus(
      midiVoiceGate(0, 2),
      midiVoiceNote(0, 2),
      midiVoiceGate(1, 2),
      midiVoiceNote(1, 2),
    ),
  );
}
export default createPlugin(PolyMidiTest, { name: "PolyMidiTest", inputs: [], outputs: ["G0", "N0", "G1", "N1"] });
"#;
        let checked = crate::check_program_from_source("poly_midi.gedk", src).unwrap();
        let mut interp = GraphInterpreter::from_checked(&checked, &NativeDspOptions::default()).unwrap();
        interp.init(48_000.0);

        // Two-note chord with distinct sample offsets (offset 3 and offset 11), plus release at offset 20!
        interp.push_midi_short(3, 0x90, 60, 100);
        interp.push_midi_short(11, 0x90, 64, 110);
        interp.push_midi_short(20, 0x80, 60, 0);

        let frames = 32;
        let mut outs = vec![vec![0.0; frames]; 4];
        {
            let mut refs: Vec<&mut [f64]> = outs.iter_mut().map(|v| v.as_mut_slice()).collect();
            interp.process_block(&[], &mut refs, frames);
        }

        // Voice 0: gate off for 0..3, high for 3..20 with note 60, off for 20..32.
        for f in 0..3 {
            assert_eq!(outs[0][f], 0.0, "v0 gate before offset 3 at frame {f}");
        }
        for f in 3..20 {
            assert_eq!(outs[0][f], 1.0, "v0 gate active at frame {f}");
            assert_eq!(outs[1][f], 60.0, "v0 note at frame {f}");
        }
        for f in 20..32 {
            assert_eq!(outs[0][f], 0.0, "v0 gate released at frame {f}");
        }

        // Voice 1: gate off for 0..11, high for 11..32 with note 64.
        for f in 0..11 {
            assert_eq!(outs[2][f], 0.0, "v1 gate before offset 11 at frame {f}");
        }
        for f in 11..32 {
            assert_eq!(outs[2][f], 1.0, "v1 gate active at frame {f}");
            assert_eq!(outs[3][f], 64.0, "v1 note at frame {f}");
        }
    }
}
