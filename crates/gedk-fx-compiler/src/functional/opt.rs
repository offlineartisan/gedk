//! Signal Graph IR optimization pipeline:
//! - Semantics-preserving normalization, structural hash-consing & α-equivalent CSE
//! - Multi-rate + `BlockDeps { slider, transport }` lattice inference
//! - Conservative `[min, max]` interval inference & raw-`set_param`-safe saturation elision
//! - Compiler-managed delay storage selection & memory accounting
//! - Temporal-dependency Tarjan SCC `-vec` chunked loop splitting & parallel-lane SoA packing

use std::collections::{HashMap, HashSet, VecDeque};

use crate::ir::{Loc, Program};
use crate::{Diagnostic, Severity};

use super::{
    BinaryOp, BlockDeps, ChunkSchedule, CompiledGraph, DEFAULT_CHUNK_SIZE, DelayLineSummary,
    DelayPlan, DelayStorage, FmaPlan, FunctionalDspSummary, HostReportIr, HostVar, Interval,
    LinearOutputForm, LinearStateSpace, LoopStage, MathFn1, MathFn2, MemoryFootprintSummary,
    MidiSignal, MidiUsage, Rate, RateTierCounts, RdTableDef, RdTablePlan, RecGroup, RecGroupId,
    STACK_SCRATCH_CAP_BYTES, SigId, SigNode, SignalGraph, SoaLaneGroup, TailReportIr, TapKind,
    TapPlan, TapSink, UnaryOp, VecCoeffExpr, eval_binary, eval_math1, eval_math2, eval_unary,
    is_exact_normal_pow2, saturate_index_f64, truthy,
};

/// Summarizes all surviving `SigNode::Midi` signals in `graph` while preserving
/// liveness-independent `poly_voice_count` whenever at least one `Voice` node remains.
pub fn compute_midi_usage(graph: &SignalGraph) -> MidiUsage {
    let mut uses_mono = false;
    let mut uses_bend = false;
    let mut uses_aftertouch = false;
    let mut used_ccs: Vec<u8> = Vec::new();
    let mut distinct_signals: Vec<MidiSignal> = Vec::new();
    let mut has_voice = false;
    let mut max_voice: usize = 0;

    for node in &graph.nodes {
        let SigNode::Midi(sig) = *node else {
            continue;
        };
        distinct_signals.push(sig);
        match sig {
            MidiSignal::MonoGate
            | MidiSignal::MonoNote
            | MidiSignal::MonoFreq
            | MidiSignal::MonoVelocity
            | MidiSignal::MonoTrigger => uses_mono = true,
            MidiSignal::Bend => uses_bend = true,
            MidiSignal::Aftertouch => uses_aftertouch = true,
            MidiSignal::Cc(cc) => used_ccs.push(cc),
            MidiSignal::Voice { voice, .. } => {
                has_voice = true;
                max_voice = max_voice.max(voice as usize);
            }
        }
    }

    used_ccs.sort_unstable();
    used_ccs.dedup();
    distinct_signals.sort_unstable();
    distinct_signals.dedup();

    let poly_voice_count = if has_voice {
        graph.poly_voice_count.unwrap_or(max_voice + 1)
    } else {
        0
    };

    MidiUsage {
        uses_mono,
        uses_bend,
        uses_aftertouch,
        used_ccs,
        poly_voice_count,
        distinct_signals,
    }
}

const SHIFT_ARRAY_MAX: usize = 16;
const MAX_DELAY_SAMPLES_HARD: usize = 4 * 1024 * 1024;
const MAX_TOTAL_DELAY_SLOTS: u64 = 64 * 1024 * 1024;

/// Compiles the raw unnormalized signal graph in `Unoptimized` mode:
/// no CSE, no normalization, no constant folding, no rate hoisting, single scalar loop.
/// Still validates delay bounds and selects safe storage so the unoptimized reference is runnable.
pub fn compile_unoptimized(
    raw: &SignalGraph,
    program: &Program,
    diags: &mut Vec<Diagnostic>,
) -> Option<CompiledGraph> {
    let graph = raw.clone();
    let n = graph.nodes.len();
    let (inferred_rates, _) = infer_rates(&graph);
    if !validate_host_report_rates(&graph, &inferred_rates, program, diags) {
        return None;
    }
    let rates = vec![Rate::Sample; n];
    let block_deps = vec![BlockDeps::NONE; n];

    // Still compute intervals solely to determine safe delay upper bounds (or report negative/unbounded delay).
    let intervals = infer_intervals(&graph, program);
    let mut delay_plans = Vec::new();
    if !plan_delays(
        &graph,
        &intervals,
        &intervals,
        false,
        0,
        program,
        diags,
        &mut delay_plans,
    ) {
        return None;
    }

    let table_plans = plan_tables(&graph, &rates, &intervals, false);
    let tap_plans = plan_taps(&graph, &intervals, false);

    // Every reachable sample node (not inside rdtable init) in simple index order (DAG is already topological).
    let table_init_only = find_table_init_only_nodes(&graph);
    let sample_order: Vec<SigId> = (0..n)
        .filter(|i| !table_init_only.contains(&SigId(*i)))
        .map(SigId)
        .collect();

    let midi_usage = compute_midi_usage(&graph);
    let stateless_silence_from_silence = is_stateless_silence_from_silence(&graph);

    let (jsfx_mem_slots, persistent_state_bytes) = compute_memory_footprint(
        &graph,
        &delay_plans,
        &table_plans,
        &midi_usage,
        0,
        0,
        0,
        0,
        program,
        diags,
    )?;

    let summary = build_summary(
        &graph,
        &rates,
        &block_deps,
        &delay_plans,
        None,
        None,
        persistent_state_bytes,
        jsfx_mem_slots,
        DEFAULT_CHUNK_SIZE,
    );

    Some(CompiledGraph {
        graph,
        rates,
        block_deps,
        intervals,
        delay_plans,
        table_plans,
        tap_plans,
        init_order: Vec::new(),
        slider_only_order: Vec::new(),
        transport_only_order: Vec::new(),
        slider_and_transport_order: Vec::new(),
        sample_order,
        chunk_schedule: None,
        jsfx_mem_slots,
        persistent_state_bytes,
        midi_usage,
        stateless_silence_from_silence,
        summary,
        fast_math: false,
        fma_plans: HashMap::new(),
        fma_consumed_muls: HashSet::new(),
        lookahead_1p: None,
        lookahead_bq: None,
    })
}

/// Full optimization pipeline for `NormalizedScalar` (`enable_vec = false`) and `Optimized` (`enable_vec = true`).
/// Strictly 0-ULP bit-identical to `Unoptimized` and `GraphInterpreter`.
pub fn compile_optimized(
    raw: &SignalGraph,
    program: &Program,
    enable_vec: bool,
    chunk_size: usize,
    diags: &mut Vec<Diagnostic>,
) -> Option<CompiledGraph> {
    compile_optimized_inner(raw, program, enable_vec, chunk_size, false, diags)
}

/// Opt-in error-bounded high-speed compilation pipeline (`FunctionalOptMode::FastMath`):
/// enables automatic Lookahead-4 Hillis-Steele 1-pole IIR prefix-scan, Linear State-Space
/// normalization for `SoaLanes` (e.g. Cytomic ZDF SVF), and FMA (`mul_add`) fusion.
pub fn compile_fast_math(
    raw: &SignalGraph,
    program: &Program,
    chunk_size: usize,
    diags: &mut Vec<Diagnostic>,
) -> Option<CompiledGraph> {
    compile_optimized_inner(raw, program, true, chunk_size, true, diags)
}

fn compile_optimized_inner(
    raw: &SignalGraph,
    program: &Program,
    enable_vec: bool,
    chunk_size: usize,
    fast_math: bool,
    diags: &mut Vec<Diagnostic>,
) -> Option<CompiledGraph> {
    let chunk_size = chunk_size.max(1);

    // 1. Validate raw delay bounds early so errors point at original source locations even if a
    //    downstream rewrite would otherwise obscure them.
    let raw_intervals = infer_intervals(raw, program);
    let mut raw_delay_check = Vec::new();
    if !plan_delays(
        raw,
        &raw_intervals,
        &raw_intervals,
        false,
        0,
        program,
        diags,
        &mut raw_delay_check,
    ) {
        return None;
    }

    // 2. Semantics-preserving normalization, structural hash-consing, delay merging,
    //    positive-gain hoisting, and α-equivalent recursive-group CSE.
    let graph = normalize_and_cse(raw, program, fast_math);

    // 3. Multi-rate & BlockDeps lattice inference.
    let (rates, block_deps) = infer_rates(&graph);

    if !validate_host_report_rates(&graph, &rates, program, diags) {
        return None;
    }

    for tap in &graph.taps {
        if let TapKind::DisplayFftMagnitude { smoothing, .. } = &tap.kind
            && rates[smoothing.0] == Rate::Sample
        {
            push_loc_error(
                program,
                diags,
                tap.loc,
                "functional-fft-sample-rate-smoothing",
                "`fftMagnitude()` `smoothing` must be a `Const`, `Init`, or `Block`-rate signal (sample-rate smoothing is not supported)".to_string(),
            );
            return None;
        }
    }

    // 4. Conservative interval inference on the normalized graph:
    //    - `intervals`: nominal bounds (uses declared slider `[min, max]` for `maxSamples` inference)
    //    - `hard_intervals`: worst-case bounds treating every slider as arbitrary `f64` (incl. NaN/±Inf)
    //      for sound saturation / bounds-check elision under raw `set_param`.
    let intervals = infer_intervals(&graph, program);
    let hard_intervals = infer_hard_intervals(&graph, program);

    // 5. Delay storage planning (with saturation elision when proven safe independent of raw set_param).
    let mut delay_plans = Vec::new();
    if !plan_delays(
        &graph,
        &intervals,
        &hard_intervals,
        true,
        if enable_vec { chunk_size } else { 0 },
        program,
        diags,
        &mut delay_plans,
    ) {
        return None;
    }

    let table_plans = plan_tables(&graph, &rates, &hard_intervals, true);
    let tap_plans = plan_taps(&graph, &hard_intervals, true);

    // 6. Partition nodes into rate-tier execution orders.
    let table_init_only = find_table_init_only_nodes(&graph);
    let mut init_order = Vec::new();
    let mut slider_only_order = Vec::new();
    let mut transport_only_order = Vec::new();
    let mut slider_and_transport_order = Vec::new();
    let mut sample_order = Vec::new();

    for i in 0..graph.nodes.len() {
        let id = SigId(i);
        if table_init_only.contains(&id) {
            continue;
        }
        match rates[i] {
            Rate::Const => {}
            Rate::Init => {
                if !matches!(graph.node(id), SigNode::Host(_)) {
                    init_order.push(id);
                }
            }
            Rate::Block => {
                if matches!(graph.node(id), SigNode::Slider(_) | SigNode::Host(_)) {
                    continue;
                }
                let deps = block_deps[i];
                match (deps.slider, deps.transport) {
                    (true, false) => slider_only_order.push(id),
                    (false, true) => transport_only_order.push(id),
                    (true, true) => slider_and_transport_order.push(id),
                    (false, false) => init_order.push(id),
                }
            }
            Rate::Sample => {
                sample_order.push(id);
            }
        }
    }

    let midi_usage = compute_midi_usage(&graph);
    let stateless_silence_from_silence = is_stateless_silence_from_silence(&graph);

    // 7. Phase 3: Temporal-dependency Tarjan SCC `-vec` chunked loop splitting & SoA parallel-lane packing.
    let chunk_schedule = if enable_vec {
        Some(build_chunk_schedule(
            &graph,
            &rates,
            &delay_plans,
            &sample_order,
            &midi_usage,
            chunk_size,
            fast_math,
        ))
    } else {
        None
    };

    let (fma_plans, fma_consumed_muls, lookahead_1p, lookahead_bq) = if fast_math {
        let la1p = super::lookahead_1p::plan_lookahead_1p(&graph, &rates, &delay_plans, &midi_usage);
        let labq = if la1p.is_none() {
            super::lookahead_bq::plan_lookahead_bq(&graph, &rates, &delay_plans, &midi_usage)
        } else {
            None
        };
        let (fmas, consumed) =
            detect_fmas(&graph, &rates, &sample_order, chunk_schedule.as_ref());
        (fmas, consumed, la1p, labq)
    } else {
        (HashMap::new(), HashSet::new(), None, None)
    };

    let (jsfx_mem_slots, persistent_state_bytes) = compute_memory_footprint(
        &graph,
        &delay_plans,
        &table_plans,
        &midi_usage,
        init_order.len(),
        slider_only_order.len(),
        transport_only_order.len(),
        slider_and_transport_order.len(),
        program,
        diags,
    )?;

    let summary = build_summary(
        &graph,
        &rates,
        &block_deps,
        &delay_plans,
        chunk_schedule.as_ref(),
        lookahead_bq.as_ref(),
        persistent_state_bytes,
        jsfx_mem_slots,
        chunk_size,
    );

    Some(CompiledGraph {
        graph,
        rates,
        block_deps,
        intervals,
        delay_plans,
        table_plans,
        tap_plans,
        init_order,
        slider_only_order,
        transport_only_order,
        slider_and_transport_order,
        sample_order,
        chunk_schedule,
        jsfx_mem_slots,
        persistent_state_bytes,
        midi_usage,
        stateless_silence_from_silence,
        summary,
        fast_math,
        fma_plans,
        fma_consumed_muls,
        lookahead_1p,
        lookahead_bq,
    })
}

fn remap_host_report(report: &HostReportIr, remap: &[SigId]) -> HostReportIr {
    HostReportIr {
        latency_samples: report
            .latency_samples
            .map(|(s, loc)| (remap[s.0], loc)),
        tail_samples: report.tail_samples.map(|(t, loc)| {
            let mapped = match t {
                TailReportIr::None => TailReportIr::None,
                TailReportIr::Infinite => TailReportIr::Infinite,
                TailReportIr::Samples(s) => TailReportIr::Samples(remap[s.0]),
            };
            (mapped, loc)
        }),
        gain_reduction_db: report
            .gain_reduction_db
            .map(|(s, loc)| (remap[s.0], loc)),
    }
}

fn validate_host_report_rates(
    graph: &SignalGraph,
    rates: &[Rate],
    program: &Program,
    diags: &mut Vec<Diagnostic>,
) -> bool {
    let mut ok = true;
    if let Some((sid, loc)) = graph.report.latency_samples
        && rates[sid.0] > Rate::Init
    {
        push_loc_error(
            program,
            diags,
            loc,
            "functional-report-rate",
            "`report.latencySamples` must be a `Const` or `Init`-rate expression (cannot depend on parameters, transport, audio input, or stateful signals)".to_string(),
        );
        ok = false;
    }
    if let Some((TailReportIr::Samples(sid), loc)) = graph.report.tail_samples
        && rates[sid.0] > Rate::Init
    {
        push_loc_error(
            program,
            diags,
            loc,
            "functional-report-rate",
            "`report.tailSamples` numeric value must be a `Const` or `Init`-rate expression (cannot depend on parameters, transport, audio input, or stateful signals)".to_string(),
        );
        ok = false;
    }
    ok
}

/// Returns `true` ONLY when `graph` is strictly stateless (no `z1`, `delay`, `feedback`,
/// stateful display ring/FFT taps, MIDI, or audio assets) AND statically proven to output exact
/// `0.0` on every channel when all audio inputs are `0.0` (no non-zero constant/DC offset or
/// autonomous generator output).
fn is_stateless_silence_from_silence(graph: &SignalGraph) -> bool {
    if !graph.rec_groups.is_empty() {
        return false;
    }
    for tap in &graph.taps {
        if matches!(
            tap.kind,
            TapKind::DisplayRing { .. } | TapKind::DisplayFftMagnitude { .. }
        ) {
            return false;
        }
    }
    for node in &graph.nodes {
        if matches!(
            node,
            SigNode::Delay { .. }
                | SigNode::RecPrev { .. }
                | SigNode::Midi(_)
                | SigNode::AudioTable { .. }
        ) {
            return false;
        }
    }

    // Abstract partial evaluation substituting `0.0` for every audio `Input(_)`.
    let mut val: Vec<Option<f64>> = vec![None; graph.nodes.len()];
    for (i, node) in graph.nodes.iter().enumerate() {
        val[i] = match *node {
            SigNode::Const(v) => Some(v),
            SigNode::Input(_) => Some(0.0),
            SigNode::Slider(_)
            | SigNode::Host(_)
            | SigNode::Midi(_)
            | SigNode::TableIndex(_)
            | SigNode::RdTable { .. }
            | SigNode::AudioTable { .. }
            | SigNode::Delay { .. }
            | SigNode::RecPrev { .. } => None,
            SigNode::Unary(op, a) => val[a.0].map(|va| eval_unary(op, va)),
            SigNode::Binary(op, a, b) => match (val[a.0], val[b.0]) {
                (Some(va), Some(vb)) => Some(eval_binary(op, va, vb)),
                (Some(0.0), None)
                    if matches!(
                        op,
                        BinaryOp::Mul
                            | BinaryOp::Div
                            | BinaryOp::Mod
                            | BinaryOp::BitAnd
                            | BinaryOp::Shl
                            | BinaryOp::Shr
                    ) =>
                {
                    Some(0.0)
                }
                (None, Some(0.0)) if matches!(op, BinaryOp::Mul | BinaryOp::BitAnd) => Some(0.0),
                _ => None,
            },
            SigNode::Math1(f, a) => val[a.0].map(|va| eval_math1(f, va)),
            SigNode::Math2(f, a, b) => match (val[a.0], val[b.0]) {
                (Some(va), Some(vb)) => Some(eval_math2(f, va, vb)),
                _ => None,
            },
            SigNode::Select {
                cond,
                when_true,
                when_false,
            } => match val[cond.0] {
                Some(c) => {
                    if truthy(c) {
                        val[when_true.0]
                    } else {
                        val[when_false.0]
                    }
                }
                None => match (val[when_true.0], val[when_false.0]) {
                    (Some(a), Some(b)) if a == 0.0 && b == 0.0 => Some(0.0),
                    _ => None,
                },
            },
        };
    }

    graph
        .outputs
        .iter()
        .all(|&o| matches!(val[o.0], Some(v) if v == 0.0))
}

// ---------------------------------------------------------------------------
// Pass 1: Semantics-preserving normalization & CSE (incl. α-equiv RecGroups)
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
enum NodeKey {
    Const(u64),
    Input(usize),
    Slider(usize),
    Host(HostVar),
    Midi(MidiSignal),
    Unary(UnaryOp, SigId),
    Binary(BinaryOp, SigId, SigId),
    Math1(MathFn1, SigId),
    Math2(MathFn2, SigId, SigId),
    Select(SigId, SigId, SigId),
    Delay(SigId, SigId, Option<usize>, bool),
    RecPrev(RecGroupId, usize),
    TableIndex(usize),
    RdTable(usize, SigId),
    AudioTable(usize, SigId, SigId),
}

fn node_key(node: &SigNode) -> NodeKey {
    match node {
        SigNode::Const(v) => NodeKey::Const(v.to_bits()),
        SigNode::Input(c) => NodeKey::Input(*c),
        SigNode::Slider(s) => NodeKey::Slider(*s),
        SigNode::Host(h) => NodeKey::Host(*h),
        SigNode::Midi(m) => NodeKey::Midi(*m),
        SigNode::Unary(op, a) => NodeKey::Unary(*op, *a),
        SigNode::Binary(op, a, b) => NodeKey::Binary(*op, *a, *b),
        SigNode::Math1(f, a) => NodeKey::Math1(*f, *a),
        SigNode::Math2(f, a, b) => NodeKey::Math2(*f, *a, *b),
        SigNode::Select {
            cond,
            when_true,
            when_false,
        } => NodeKey::Select(*cond, *when_true, *when_false),
        SigNode::Delay {
            input,
            delay,
            max_samples,
            pre_saturated,
            ..
        } => NodeKey::Delay(*input, *delay, *max_samples, *pre_saturated),
        SigNode::RecPrev { group, lane } => NodeKey::RecPrev(*group, *lane),
        SigNode::TableIndex(t) => NodeKey::TableIndex(*t),
        SigNode::RdTable { table, index, .. } => NodeKey::RdTable(*table, *index),
        SigNode::AudioTable {
            asset,
            frame,
            channel,
            ..
        } => NodeKey::AudioTable(*asset, *frame, *channel),
    }
}

struct HashConsBuilder {
    graph: SignalGraph,
    intern: HashMap<NodeKey, SigId>,
    time_invariant: Vec<bool>,
    block_or_slower: Vec<bool>,
    fast_math: bool,
}

impl HashConsBuilder {
    fn new(fast_math: bool) -> Self {
        Self {
            graph: SignalGraph::default(),
            intern: HashMap::new(),
            time_invariant: Vec::new(),
            block_or_slower: Vec::new(),
            fast_math,
        }
    }

    fn intern_node(&mut self, node: SigNode) -> SigId {
        let key = node_key(&node);
        if let Some(&id) = self.intern.get(&key) {
            return id;
        }
        let ti = match &node {
            SigNode::Const(_) | SigNode::TableIndex(_) => true,
            SigNode::Host(HostVar::Srate | HostVar::NumCh) => true,
            SigNode::Unary(_, a) | SigNode::Math1(_, a) => self.is_time_invariant(*a),
            SigNode::Binary(_, a, b)
            | SigNode::Math2(_, a, b)
            | SigNode::AudioTable {
                frame: a,
                channel: b,
                ..
            } => {
                self.is_time_invariant(*a) && self.is_time_invariant(*b)
            }
            SigNode::Select {
                cond,
                when_true,
                when_false,
            } => {
                self.is_time_invariant(*cond)
                    && self.is_time_invariant(*when_true)
                    && self.is_time_invariant(*when_false)
            }
            _ => false,
        };
        let bos = match &node {
            SigNode::Const(_) | SigNode::TableIndex(_) | SigNode::Slider(_) | SigNode::Host(_) => {
                true
            }
            SigNode::Unary(_, a) | SigNode::Math1(_, a) => self.is_block_or_slower(*a),
            SigNode::Binary(_, a, b) | SigNode::Math2(_, a, b) => {
                self.is_block_or_slower(*a) && self.is_block_or_slower(*b)
            }
            SigNode::Select {
                cond,
                when_true,
                when_false,
            } => {
                self.is_block_or_slower(*cond)
                    && self.is_block_or_slower(*when_true)
                    && self.is_block_or_slower(*when_false)
            }
            SigNode::Input(_)
            | SigNode::Midi(_)
            | SigNode::RecPrev { .. }
            | SigNode::Delay { .. }
            | SigNode::RdTable { .. }
            | SigNode::AudioTable { .. } => false,
        };
        let id = self.graph.push(node);
        self.time_invariant.push(ti);
        self.block_or_slower.push(bos);
        self.intern.insert(key, id);
        id
    }

    fn c(&mut self, v: f64) -> SigId {
        self.intern_node(SigNode::Const(v))
    }

    fn const_val(&self, id: SigId) -> Option<f64> {
        match self.graph.node(id) {
            SigNode::Const(v) => Some(*v),
            _ => None,
        }
    }

    fn is_time_invariant(&self, id: SigId) -> bool {
        self.time_invariant.get(id.0).copied().unwrap_or(false)
    }

    fn is_block_or_slower(&self, id: SigId) -> bool {
        self.block_or_slower.get(id.0).copied().unwrap_or(false)
    }

    fn try_hoist_const_mul_past_inv(
        &mut self,
        inv: SigId,
        prod: SigId,
        program: &Program,
        delay_upper_cache: &HashMap<SigId, usize>,
    ) -> Option<SigId> {
        if !self.is_block_or_slower(inv) || self.is_block_or_slower(prod) {
            return None;
        }
        let SigNode::Binary(BinaryOp::Mul, p0, p1) = *self.graph.node(prod) else {
            return None;
        };
        let (x, c_id) = if let Some(c) = self.const_val(p1)
            && c.is_finite()
            && c != 0.0
            && c.abs() >= 1e-100
            && c.abs() <= 1e100
            && !self.is_block_or_slower(p0)
        {
            (p0, p1)
        } else if let Some(c) = self.const_val(p0)
            && c.is_finite()
            && c != 0.0
            && c.abs() >= 1e-100
            && c.abs() <= 1e100
            && !self.is_block_or_slower(p1)
        {
            (p1, p0)
        } else {
            return None;
        };
        let new_inv = self.build_normalized(
            SigNode::Binary(BinaryOp::Mul, inv, c_id),
            program,
            delay_upper_cache,
        );
        Some(self.build_normalized(
            SigNode::Binary(BinaryOp::Mul, x, new_inv),
            program,
            delay_upper_cache,
        ))
    }

    fn emit_saturated_offset(&mut self, d: SigId, max_d: usize) -> SigId {
        if let Some(v) = self.const_val(d) {
            return self.c(saturate_index_f64(v, max_d) as f64);
        }
        // Build exact f64 saturation matching `saturate_index_f64`:
        // finite = (d == d) && (abs(d) < Infinity) -> Select(finite, min(max(trunc(d), 0), max_d), 0)
        let is_not_nan = self.intern_node(SigNode::Binary(BinaryOp::Eq, d, d));
        let abs_d = self.intern_node(SigNode::Math1(MathFn1::Abs, d));
        let inf = self.c(f64::INFINITY);
        let is_not_inf = self.intern_node(SigNode::Binary(BinaryOp::Lt, abs_d, inf));
        let zero = self.c(0.0);
        let is_finite = self.intern_node(SigNode::Select {
            cond: is_not_nan,
            when_true: is_not_inf,
            when_false: zero,
        });
        let trunc_d = self.intern_node(SigNode::Math1(MathFn1::Trunc, d));
        let lo = self.intern_node(SigNode::Math2(MathFn2::Max, trunc_d, zero));
        let upper = self.c(max_d as f64);
        let clamped = self.intern_node(SigNode::Math2(MathFn2::Min, lo, upper));
        self.intern_node(SigNode::Select {
            cond: is_finite,
            when_true: clamped,
            when_false: zero,
        })
    }

    fn build_normalized(
        &mut self,
        node: SigNode,
        program: &Program,
        delay_upper_cache: &HashMap<SigId, usize>,
    ) -> SigId {
        match node {
            SigNode::Unary(op, a) => {
                if let Some(va) = self.const_val(a) {
                    return self.c(eval_unary(op, va));
                }
                // Exact identity: --x == x for all IEEE f64 (preserves -0.0, NaN, ±Inf)
                if op == UnaryOp::Neg
                    && let SigNode::Unary(UnaryOp::Neg, inner) = self.graph.node(a)
                {
                    return *inner;
                }
                self.intern_node(SigNode::Unary(op, a))
            }
            SigNode::Binary(op, a, b) => {
                if let (Some(va), Some(vb)) = (self.const_val(a), self.const_val(b)) {
                    return self.c(eval_binary(op, va, vb));
                }
                match op {
                    BinaryOp::Mul => {
                        // Exact f64 identities: x * 1.0 == x, 1.0 * x == x (preserves -0.0, NaN, ±Inf).
                        if self.const_val(b).is_some_and(|v| v.to_bits() == 1.0_f64.to_bits()) {
                            return a;
                        }
                        if self.const_val(a).is_some_and(|v| v.to_bits() == 1.0_f64.to_bits()) {
                            return b;
                        }
                        // FastMath: fold `inv * (x * c)` -> `x * (inv * c)` (and symmetric forms)
                        // so the block-or-slower `inv * c` product hoists out of the sample loop.
                        if self.fast_math {
                            if let Some(folded) = self.try_hoist_const_mul_past_inv(
                                a,
                                b,
                                program,
                                delay_upper_cache,
                            ) {
                                return folded;
                            }
                            if let Some(folded) = self.try_hoist_const_mul_past_inv(
                                b,
                                a,
                                program,
                                delay_upper_cache,
                            ) {
                                return folded;
                            }
                        }
                        // Canonical commutative order for hash-consing (Const on RHS, else smaller SigId on LHS).
                        let (a, b) = if self.const_val(a).is_some() && self.const_val(b).is_none() {
                            (b, a)
                        } else if self.const_val(a).is_none()
                            && self.const_val(b).is_none()
                            && a > b
                        {
                            (b, a)
                        } else {
                            (a, b)
                        };
                        self.intern_node(SigNode::Binary(BinaryOp::Mul, a, b))
                    }
                    BinaryOp::Add => {
                        // Canonical commutative order (NOTE: do NOT eliminate `x + 0.0` because `-0.0 + 0.0 == +0.0`!).
                        let (a, b) = if self.const_val(a).is_some() && self.const_val(b).is_none() {
                            (b, a)
                        } else if self.const_val(a).is_none()
                            && self.const_val(b).is_none()
                            && a > b
                        {
                            (b, a)
                        } else {
                            (a, b)
                        };
                        self.intern_node(SigNode::Binary(BinaryOp::Add, a, b))
                    }
                    BinaryOp::Div => {
                        if let Some(vb) = self.const_val(b) {
                            if vb.to_bits() == 1.0_f64.to_bits() {
                                return a;
                            }
                            if vb == 0.0 {
                                // Unified numeric contract: `x / 0` evaluates to `+0.0`.
                                return self.c(0.0);
                            }
                            if is_exact_normal_pow2(vb) {
                                let inv = self.c(1.0 / vb);
                                return self.intern_node(SigNode::Binary(BinaryOp::Mul, a, inv));
                            }
                        }
                        self.intern_node(SigNode::Binary(BinaryOp::Div, a, b))
                    }
                    BinaryOp::Mod => {
                        if let Some(vb) = self.const_val(b)
                            && vb == 0.0
                        {
                            return self.c(0.0);
                        }
                        self.intern_node(SigNode::Binary(BinaryOp::Mod, a, b))
                    }
                    _ => self.intern_node(SigNode::Binary(op, a, b)),
                }
            }
            SigNode::Math1(f, a) => {
                if let Some(va) = self.const_val(a) {
                    return self.c(eval_math1(f, va));
                }
                self.intern_node(SigNode::Math1(f, a))
            }
            SigNode::Math2(f, a, b) => {
                if let (Some(va), Some(vb)) = (self.const_val(a), self.const_val(b)) {
                    return self.c(eval_math2(f, va, vb));
                }
                self.intern_node(SigNode::Math2(f, a, b))
            }
            SigNode::Select {
                cond,
                when_true,
                when_false,
            } => {
                if let Some(vc) = self.const_val(cond) {
                    return if truthy(vc) { when_true } else { when_false };
                }
                if when_true == when_false {
                    return when_true;
                }
                self.intern_node(SigNode::Select {
                    cond,
                    when_true,
                    when_false,
                })
            }
            SigNode::Delay {
                input,
                delay,
                max_samples,
                pre_saturated,
                loc,
            } => {
                // 1. Zero-delay elimination: `delay(x, 0)` -> `x`
                if let Some(vd) = self.const_val(delay)
                    && saturate_index_f64(vd, max_samples.unwrap_or(MAX_DELAY_SAMPLES_HARD)) == 0
                {
                    return input;
                }

                // 2. Positive finite constant gain hoisting past delay:
                //    `delay(x * c, d, M)` -> `delay(x, d, M) * c` ONLY for finite `c > 0.0`
                //    (preserves startup `+0.0 * c == +0.0`, `-0.0 * c == -0.0`, `NaN`/`±Inf`).
                if let SigNode::Binary(BinaryOp::Mul, mul_a, mul_b) = self.graph.node(input).clone()
                {
                    if let Some(c) = self.const_val(mul_b)
                        && c.is_finite()
                        && c > 0.0
                    {
                        let inner_d = self.build_normalized(
                            SigNode::Delay {
                                input: mul_a,
                                delay,
                                max_samples,
                                pre_saturated,
                                loc,
                            },
                            program,
                            delay_upper_cache,
                        );
                        return self.intern_node(SigNode::Binary(BinaryOp::Mul, inner_d, mul_b));
                    }
                    if let Some(c) = self.const_val(mul_a)
                        && c.is_finite()
                        && c > 0.0
                    {
                        let inner_d = self.build_normalized(
                            SigNode::Delay {
                                input: mul_b,
                                delay,
                                max_samples,
                                pre_saturated,
                                loc,
                            },
                            program,
                            delay_upper_cache,
                        );
                        return self.intern_node(SigNode::Binary(BinaryOp::Mul, inner_d, mul_a));
                    }
                }

                // 3. Time-invariant delay merging: `delay(delay(x, d1, M1), d2, M2)`
                //    ONLY when inner `d1` is statically time-invariant (`Const` or `Init`),
                //    summing the INDIVIDUALLY converted & saturated integer offsets with checked arithmetic!
                if let SigNode::Delay {
                    input: x,
                    delay: d1,
                    max_samples: m1_opt,
                    pre_saturated: _,
                    ..
                } = self.graph.node(input).clone()
                    && self.is_time_invariant(d1)
                {
                    let m1 = m1_opt.or_else(|| delay_upper_cache.get(&input).copied());
                    let m2 = max_samples.or_else(|| {
                        self.const_val(delay)
                            .and_then(|v| (v.is_finite() && v >= 0.0).then_some(v.trunc() as usize))
                    });
                    if let (Some(u1), Some(u2)) = (m1, m2)
                        && let Some(u_sum) = u1.checked_add(u2)
                        && u_sum <= MAX_DELAY_SAMPLES_HARD
                    {
                        let sat1 = self.emit_saturated_offset(d1, u1);
                        let sat2 = self.emit_saturated_offset(delay, u2);
                        let merged_delay =
                            if let (Some(v1), Some(v2)) = (self.const_val(sat1), self.const_val(sat2))
                            {
                                self.c(v1 + v2)
                            } else {
                                self.intern_node(SigNode::Binary(BinaryOp::Add, sat1, sat2))
                            };
                        return self.intern_node(SigNode::Delay {
                            input: x,
                            delay: merged_delay,
                            max_samples: Some(u_sum),
                            pre_saturated: true,
                            loc,
                        });
                    }
                }

                self.intern_node(SigNode::Delay {
                    input,
                    delay,
                    max_samples,
                    pre_saturated,
                    loc,
                })
            }
            other => self.intern_node(other),
        }
    }
}

fn normalize_and_cse(raw: &SignalGraph, program: &Program, fast_math: bool) -> SignalGraph {
    let mut cur = raw.clone();

    // Fixed-point loop (typically converges in 2 iterations: normalize -> α-equiv RecGroup CSE -> normalize).
    for _pass in 0..4 {
        let intervals = infer_intervals(&cur, program);
        let mut delay_upper_cache = HashMap::new();
        for (i, node) in cur.nodes.iter().enumerate() {
            if let SigNode::Delay {
                delay, max_samples, ..
            } = node
            {
                let upper = max_samples.or_else(|| {
                    let iv = intervals[delay.0];
                    (iv.is_finite_bounded() && iv.min >= 0.0).then_some(iv.max.trunc() as usize)
                });
                if let Some(u) = upper {
                    delay_upper_cache.insert(SigId(i), u);
                }
            }
        }

        let mut builder = HashConsBuilder::new(fast_math);
        let mut remap = vec![SigId(0); cur.nodes.len()];
        let mut remapped_upper = HashMap::new();

        for (i, node) in cur.nodes.iter().enumerate() {
            let mapped = remap_node(node, &remap);
            let new_id = builder.build_normalized(mapped, program, &remapped_upper);
            remap[i] = new_id;
            if let Some(&u) = delay_upper_cache.get(&SigId(i)) {
                remapped_upper.insert(new_id, u);
            }
        }

        builder.graph.rec_groups = cur
            .rec_groups
            .iter()
            .map(|rg| RecGroup {
                id: rg.id,
                width: rg.width,
                next: rg.next.iter().map(|&s| remap[s.0]).collect(),
                loc: rg.loc,
            })
            .collect();
        builder.graph.tables = cur
            .tables
            .iter()
            .map(|t| RdTableDef {
                size: t.size,
                init_expr: remap[t.init_expr.0],
                loc: t.loc,
            })
            .collect();
        builder.graph.outputs = cur.outputs.iter().map(|&s| remap[s.0]).collect();
        builder.graph.report = remap_host_report(&cur.report, &remap);
        builder.graph.poly_voice_count = cur.poly_voice_count;
        builder.graph.taps = cur
            .taps
            .iter()
            .map(|t| TapSink {
                kind: match &t.kind {
                    TapKind::Meter {
                        meter_decl_idx,
                        global_id,
                        signal,
                    } => TapKind::Meter {
                        meter_decl_idx: *meter_decl_idx,
                        global_id: *global_id,
                        signal: remap[signal.0],
                    },
                    TapKind::DisplayRing {
                        display_decl_idx,
                        buffer_id,
                        length,
                        signal,
                    } => TapKind::DisplayRing {
                        display_decl_idx: *display_decl_idx,
                        buffer_id: *buffer_id,
                        length: *length,
                        signal: remap[signal.0],
                    },
                    TapKind::DisplayIndexed {
                        display_decl_idx,
                        buffer_id,
                        length,
                        index,
                        signal,
                    } => TapKind::DisplayIndexed {
                        display_decl_idx: *display_decl_idx,
                        buffer_id: *buffer_id,
                        length: *length,
                        index: remap[index.0],
                        signal: remap[signal.0],
                    },
                    TapKind::DisplayFftMagnitude {
                        display_decl_idx,
                        buffer_id,
                        size,
                        hop,
                        window,
                        signal,
                        smoothing,
                        db,
                        floor,
                    } => TapKind::DisplayFftMagnitude {
                        display_decl_idx: *display_decl_idx,
                        buffer_id: *buffer_id,
                        size: *size,
                        hop: *hop,
                        window: *window,
                        signal: remap[signal.0],
                        smoothing: remap[smoothing.0],
                        db: *db,
                        floor: *floor,
                    },
                },
                loc: t.loc,
            })
            .collect();

        // α-equivalent CSE for recursive groups:
        let merged_rec = dedup_alpha_equiv_rec_groups(&mut builder.graph);
        let pruned = prune_unreachable(&builder.graph);
        let changed = merged_rec || pruned.nodes.len() != cur.nodes.len();
        cur = pruned;
        if !changed {
            break;
        }
    }

    cur
}

fn remap_node(node: &SigNode, remap: &[SigId]) -> SigNode {
    match node {
        SigNode::Const(v) => SigNode::Const(*v),
        SigNode::Input(c) => SigNode::Input(*c),
        SigNode::Slider(s) => SigNode::Slider(*s),
        SigNode::Host(h) => SigNode::Host(*h),
        SigNode::Midi(m) => SigNode::Midi(*m),
        SigNode::Unary(op, a) => SigNode::Unary(*op, remap[a.0]),
        SigNode::Binary(op, a, b) => SigNode::Binary(*op, remap[a.0], remap[b.0]),
        SigNode::Math1(f, a) => SigNode::Math1(*f, remap[a.0]),
        SigNode::Math2(f, a, b) => SigNode::Math2(*f, remap[a.0], remap[b.0]),
        SigNode::Select {
            cond,
            when_true,
            when_false,
        } => SigNode::Select {
            cond: remap[cond.0],
            when_true: remap[when_true.0],
            when_false: remap[when_false.0],
        },
        SigNode::Delay {
            input,
            delay,
            max_samples,
            pre_saturated,
            loc,
        } => SigNode::Delay {
            input: remap[input.0],
            delay: remap[delay.0],
            max_samples: *max_samples,
            pre_saturated: *pre_saturated,
            loc: *loc,
        },
        SigNode::RecPrev { group, lane } => SigNode::RecPrev {
            group: *group,
            lane: *lane,
        },
        SigNode::TableIndex(t) => SigNode::TableIndex(*t),
        SigNode::RdTable { table, index, loc } => SigNode::RdTable {
            table: *table,
            index: remap[index.0],
            loc: *loc,
        },
        SigNode::AudioTable {
            asset,
            frame,
            channel,
            loc,
        } => SigNode::AudioTable {
            asset: *asset,
            frame: remap[frame.0],
            channel: remap[channel.0],
            loc: *loc,
        },
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
enum AlphaNodeKey {
    Const(u64),
    Input(usize),
    Slider(usize),
    Host(HostVar),
    Midi(MidiSignal),
    Unary(UnaryOp, usize),
    Binary(BinaryOp, usize, usize),
    Math1(MathFn1, usize),
    Math2(MathFn2, usize, usize),
    Select(usize, usize, usize),
    Delay(usize, usize, Option<usize>, bool),
    SelfLane(usize),
    OtherRec(usize, usize),
    TableIndex(usize),
    RdTable(usize, usize),
    AudioTable(usize, usize, usize),
}

/// Detects α-equivalent `RecGroup`s (identical width and identical `next` DAGs when each
/// group's own `RecPrev { group: self, lane }` is replaced by a canonical `SelfLane(lane)`),
/// remapping duplicate `RecPrev` references to the canonical group.
///
/// Uses structural hash-consing to integer IDs (`O(V)` time and space, iterative, no
/// exponential string concatenation on shared DAGs).
fn dedup_alpha_equiv_rec_groups(graph: &mut SignalGraph) -> bool {
    if graph.rec_groups.len() < 2 {
        return false;
    }

    let mut intern: HashMap<AlphaNodeKey, usize> = HashMap::new();
    let mut sig_map: HashMap<(usize, Vec<usize>), RecGroupId> = HashMap::new();
    let mut rec_remap: HashMap<RecGroupId, RecGroupId> = HashMap::new();

    for rg in &graph.rec_groups {
        let mut keys = Vec::with_capacity(rg.width);
        let mut cache: HashMap<SigId, usize> = HashMap::new();
        for &next_id in &rg.next {
            keys.push(alpha_id(graph, next_id, rg.id, &mut intern, &mut cache));
        }
        let full_key = (rg.width, keys);
        if let Some(&canon) = sig_map.get(&full_key) {
            rec_remap.insert(rg.id, canon);
        } else {
            sig_map.insert(full_key, rg.id);
        }
    }

    if rec_remap.is_empty() {
        return false;
    }

    for node in &mut graph.nodes {
        if let SigNode::RecPrev { group, .. } = node
            && let Some(&canon) = rec_remap.get(group)
        {
            *group = canon;
        }
    }
    true
}

fn alpha_id(
    graph: &SignalGraph,
    root: SigId,
    self_group: RecGroupId,
    intern: &mut HashMap<AlphaNodeKey, usize>,
    cache: &mut HashMap<SigId, usize>,
) -> usize {
    let mut stack: Vec<(SigId, bool)> = vec![(root, false)];
    while let Some((id, children_done)) = stack.pop() {
        if cache.contains_key(&id) {
            continue;
        }
        if !children_done {
            stack.push((id, true));
            match graph.node(id) {
                SigNode::Unary(_, a) | SigNode::Math1(_, a) | SigNode::RdTable { index: a, .. } => {
                    if !cache.contains_key(a) {
                        stack.push((*a, false));
                    }
                }
                SigNode::Binary(_, a, b)
                | SigNode::Math2(_, a, b)
                | SigNode::Delay { input: a, delay: b, .. }
                | SigNode::AudioTable {
                    frame: a,
                    channel: b,
                    ..
                } => {
                    if !cache.contains_key(b) {
                        stack.push((*b, false));
                    }
                    if !cache.contains_key(a) {
                        stack.push((*a, false));
                    }
                }
                SigNode::Select {
                    cond,
                    when_true,
                    when_false,
                } => {
                    if !cache.contains_key(when_false) {
                        stack.push((*when_false, false));
                    }
                    if !cache.contains_key(when_true) {
                        stack.push((*when_true, false));
                    }
                    if !cache.contains_key(cond) {
                        stack.push((*cond, false));
                    }
                }
                _ => {}
            }
            continue;
        }
        let key = match graph.node(id) {
            SigNode::Const(v) => AlphaNodeKey::Const(v.to_bits()),
            SigNode::Input(c) => AlphaNodeKey::Input(*c),
            SigNode::Slider(s) => AlphaNodeKey::Slider(*s),
            SigNode::Host(h) => AlphaNodeKey::Host(*h),
            SigNode::Midi(m) => AlphaNodeKey::Midi(*m),
            SigNode::Unary(op, a) => AlphaNodeKey::Unary(*op, cache[a]),
            SigNode::Binary(op, a, b) => AlphaNodeKey::Binary(*op, cache[a], cache[b]),
            SigNode::Math1(f, a) => AlphaNodeKey::Math1(*f, cache[a]),
            SigNode::Math2(f, a, b) => AlphaNodeKey::Math2(*f, cache[a], cache[b]),
            SigNode::Select {
                cond,
                when_true,
                when_false,
            } => AlphaNodeKey::Select(cache[cond], cache[when_true], cache[when_false]),
            SigNode::Delay {
                input,
                delay,
                max_samples,
                pre_saturated,
                ..
            } => AlphaNodeKey::Delay(cache[input], cache[delay], *max_samples, *pre_saturated),
            SigNode::RecPrev { group, lane } => {
                if *group == self_group {
                    AlphaNodeKey::SelfLane(*lane)
                } else {
                    AlphaNodeKey::OtherRec(group.0, *lane)
                }
            }
            SigNode::TableIndex(t) => AlphaNodeKey::TableIndex(*t),
            SigNode::RdTable { table, index, .. } => AlphaNodeKey::RdTable(*table, cache[index]),
            SigNode::AudioTable {
                asset,
                frame,
                channel,
                ..
            } => AlphaNodeKey::AudioTable(*asset, cache[frame], cache[channel]),
        };
        let next_id = intern.len();
        let canon = *intern.entry(key).or_insert(next_id);
        cache.insert(id, canon);
    }
    cache[&root]
}

/// Prunes unreachable nodes, `RecGroup`s, and `RdTable`s while keeping all `outputs` and
/// ordered `taps` as roots.
pub fn prune_unreachable(graph: &SignalGraph) -> SignalGraph {
    let mut live_nodes = vec![false; graph.nodes.len()];
    let mut live_recs = vec![false; graph.rec_groups.len()];
    let mut live_tables = vec![false; graph.tables.len()];
    let mut stack: Vec<SigId> = Vec::new();

    for &o in &graph.outputs {
        stack.push(o);
    }
    if let Some((s, _)) = graph.report.latency_samples {
        stack.push(s);
    }
    if let Some((TailReportIr::Samples(s), _)) = graph.report.tail_samples {
        stack.push(s);
    }
    if let Some((s, _)) = graph.report.gain_reduction_db {
        stack.push(s);
    }
    for tap in &graph.taps {
        match &tap.kind {
            TapKind::Meter { signal, .. } | TapKind::DisplayRing { signal, .. } => {
                stack.push(*signal);
            }
            TapKind::DisplayIndexed { index, signal, .. } => {
                stack.push(*index);
                stack.push(*signal);
            }
            TapKind::DisplayFftMagnitude {
                signal, smoothing, ..
            } => {
                stack.push(*signal);
                stack.push(*smoothing);
            }
        }
    }

    while let Some(id) = stack.pop() {
        if live_nodes[id.0] {
            continue;
        }
        live_nodes[id.0] = true;
        match graph.node(id) {
            SigNode::Unary(_, a) | SigNode::Math1(_, a) => stack.push(*a),
            SigNode::Binary(_, a, b)
            | SigNode::Math2(_, a, b)
            | SigNode::AudioTable {
                frame: a,
                channel: b,
                ..
            } => {
                stack.push(*a);
                stack.push(*b);
            }
            SigNode::Select {
                cond,
                when_true,
                when_false,
            } => {
                stack.push(*cond);
                stack.push(*when_true);
                stack.push(*when_false);
            }
            SigNode::Delay { input, delay, .. } => {
                stack.push(*input);
                stack.push(*delay);
            }
            SigNode::RecPrev { group, .. } => {
                if !live_recs[group.0] {
                    live_recs[group.0] = true;
                    for &next_id in &graph.rec_groups[group.0].next {
                        stack.push(next_id);
                    }
                }
            }
            SigNode::RdTable { table, index, .. } => {
                stack.push(*index);
                if !live_tables[*table] {
                    live_tables[*table] = true;
                    stack.push(graph.tables[*table].init_expr);
                }
            }
            _ => {}
        }
    }

    let mut rec_remap: Vec<Option<RecGroupId>> = vec![None; graph.rec_groups.len()];
    let mut new_recs = Vec::new();
    for (i, rg) in graph.rec_groups.iter().enumerate() {
        if live_recs[i] {
            let nid = RecGroupId(new_recs.len());
            rec_remap[i] = Some(nid);
            new_recs.push(rg.clone());
        }
    }

    let mut tbl_remap: Vec<Option<usize>> = vec![None; graph.tables.len()];
    let mut new_tables = Vec::new();
    for (i, t) in graph.tables.iter().enumerate() {
        if live_tables[i] {
            let nid = new_tables.len();
            tbl_remap[i] = Some(nid);
            new_tables.push(t.clone());
        }
    }

    let mut node_remap = vec![SigId(0); graph.nodes.len()];
    let mut new_nodes = Vec::new();
    for (i, node) in graph.nodes.iter().enumerate() {
        if !live_nodes[i] {
            continue;
        }
        let nid = SigId(new_nodes.len());
        node_remap[i] = nid;
        let mut mapped = remap_node(node, &node_remap);
        match &mut mapped {
            SigNode::RecPrev { group, .. } => {
                *group = rec_remap[group.0].unwrap();
            }
            SigNode::RdTable { table, .. } | SigNode::TableIndex(table) => {
                *table = tbl_remap[*table].unwrap();
            }
            _ => {}
        }
        new_nodes.push(mapped);
    }

    for (new_idx, rg) in new_recs.iter_mut().enumerate() {
        rg.id = RecGroupId(new_idx);
        for s in &mut rg.next {
            *s = node_remap[s.0];
        }
    }
    for t in &mut new_tables {
        t.init_expr = node_remap[t.init_expr.0];
    }

    let new_outputs = graph.outputs.iter().map(|&s| node_remap[s.0]).collect();
    let new_taps = graph
        .taps
        .iter()
        .map(|t| TapSink {
            kind: match &t.kind {
                TapKind::Meter {
                    meter_decl_idx,
                    global_id,
                    signal,
                } => TapKind::Meter {
                    meter_decl_idx: *meter_decl_idx,
                    global_id: *global_id,
                    signal: node_remap[signal.0],
                },
                TapKind::DisplayRing {
                    display_decl_idx,
                    buffer_id,
                    length,
                    signal,
                } => TapKind::DisplayRing {
                    display_decl_idx: *display_decl_idx,
                    buffer_id: *buffer_id,
                    length: *length,
                    signal: node_remap[signal.0],
                },
                TapKind::DisplayIndexed {
                    display_decl_idx,
                    buffer_id,
                    length,
                    index,
                    signal,
                } => TapKind::DisplayIndexed {
                    display_decl_idx: *display_decl_idx,
                    buffer_id: *buffer_id,
                    length: *length,
                    index: node_remap[index.0],
                    signal: node_remap[signal.0],
                },
                TapKind::DisplayFftMagnitude {
                    display_decl_idx,
                    buffer_id,
                    size,
                    hop,
                    window,
                    signal,
                    smoothing,
                    db,
                    floor,
                } => TapKind::DisplayFftMagnitude {
                    display_decl_idx: *display_decl_idx,
                    buffer_id: *buffer_id,
                    size: *size,
                    hop: *hop,
                    window: *window,
                    signal: node_remap[signal.0],
                    smoothing: node_remap[smoothing.0],
                    db: *db,
                    floor: *floor,
                },
            },
            loc: t.loc,
        })
        .collect();

    let has_surviving_voice = new_nodes
        .iter()
        .any(|n| matches!(n, SigNode::Midi(MidiSignal::Voice { .. })));

    SignalGraph {
        nodes: new_nodes,
        rec_groups: new_recs,
        tables: new_tables,
        outputs: new_outputs,
        taps: new_taps,
        report: remap_host_report(&graph.report, &node_remap),
        poly_voice_count: if has_surviving_voice {
            graph.poly_voice_count
        } else {
            None
        },
    }
}

// ---------------------------------------------------------------------------
// Pass 2: Multi-rate & BlockDeps lattice inference
// ---------------------------------------------------------------------------

fn infer_rates(graph: &SignalGraph) -> (Vec<Rate>, Vec<BlockDeps>) {
    let n = graph.nodes.len();
    let mut rates = vec![Rate::Const; n];
    let mut deps = vec![BlockDeps::NONE; n];

    // Nodes are topologically ordered because the node DAG is acyclic (RecPrev is a leaf).
    for (i, node) in graph.nodes.iter().enumerate() {
        let (r, d) = match node {
            SigNode::Const(_) | SigNode::TableIndex(_) => (Rate::Const, BlockDeps::NONE),
            SigNode::Host(hv) => (hv.rate(), hv.block_deps()),
            SigNode::Slider(_) => (Rate::Block, BlockDeps::SLIDER),
            SigNode::Input(_) | SigNode::Midi(_) | SigNode::RecPrev { .. } => {
                (Rate::Sample, BlockDeps::NONE)
            }
            SigNode::Delay { .. } => (Rate::Sample, BlockDeps::NONE),
            SigNode::RdTable { index, .. } => {
                let r = rates[index.0].max(Rate::Init);
                let d = if r == Rate::Block {
                    deps[index.0]
                } else {
                    BlockDeps::NONE
                };
                (r, d)
            }
            SigNode::AudioTable { frame, channel, .. } => {
                let r = rates[frame.0].max(rates[channel.0]).max(Rate::Init);
                let d = if r == Rate::Block {
                    let da = if rates[frame.0] == Rate::Block {
                        deps[frame.0]
                    } else {
                        BlockDeps::NONE
                    };
                    let db = if rates[channel.0] == Rate::Block {
                        deps[channel.0]
                    } else {
                        BlockDeps::NONE
                    };
                    da.union(db)
                } else {
                    BlockDeps::NONE
                };
                (r, d)
            }
            SigNode::Unary(_, a) | SigNode::Math1(_, a) => (rates[a.0], deps[a.0]),
            SigNode::Binary(_, a, b) | SigNode::Math2(_, a, b) => {
                let r = rates[a.0].max(rates[b.0]);
                let d = if r == Rate::Block {
                    let da = if rates[a.0] == Rate::Block {
                        deps[a.0]
                    } else {
                        BlockDeps::NONE
                    };
                    let db = if rates[b.0] == Rate::Block {
                        deps[b.0]
                    } else {
                        BlockDeps::NONE
                    };
                    da.union(db)
                } else {
                    BlockDeps::NONE
                };
                (r, d)
            }
            SigNode::Select {
                cond,
                when_true,
                when_false,
            } => {
                let r = rates[cond.0]
                    .max(rates[when_true.0])
                    .max(rates[when_false.0]);
                let d = if r == Rate::Block {
                    let mut u = BlockDeps::NONE;
                    for &s in &[cond, when_true, when_false] {
                        if rates[s.0] == Rate::Block {
                            u = u.union(deps[s.0]);
                        }
                    }
                    u
                } else {
                    BlockDeps::NONE
                };
                (r, d)
            }
        };
        rates[i] = r;
        deps[i] = d;
    }

    (rates, deps)
}

fn find_table_init_only_nodes(graph: &SignalGraph) -> HashSet<SigId> {
    // Nodes reachable from runtime roots (outputs, report, taps, rec_groups).
    let mut runtime = HashSet::new();
    let mut stack: Vec<SigId> = Vec::new();
    stack.extend(graph.outputs.iter().copied());
    if let Some((s, _)) = graph.report.latency_samples {
        stack.push(s);
    }
    if let Some((TailReportIr::Samples(s), _)) = graph.report.tail_samples {
        stack.push(s);
    }
    if let Some((s, _)) = graph.report.gain_reduction_db {
        stack.push(s);
    }
    for rg in &graph.rec_groups {
        stack.extend(rg.next.iter().copied());
    }
    for tap in &graph.taps {
        match &tap.kind {
            TapKind::Meter { signal, .. } | TapKind::DisplayRing { signal, .. } => {
                stack.push(*signal);
            }
            TapKind::DisplayIndexed { index, signal, .. } => {
                stack.push(*index);
                stack.push(*signal);
            }
            TapKind::DisplayFftMagnitude {
                signal, smoothing, ..
            } => {
                stack.push(*signal);
                stack.push(*smoothing);
            }
        }
    }
    while let Some(id) = stack.pop() {
        if !runtime.insert(id) {
            continue;
        }
        match graph.node(id) {
            SigNode::Unary(_, a) | SigNode::Math1(_, a) => stack.push(*a),
            SigNode::Binary(_, a, b)
            | SigNode::Math2(_, a, b)
            | SigNode::AudioTable {
                frame: a,
                channel: b,
                ..
            } => {
                stack.push(*a);
                stack.push(*b);
            }
            SigNode::Select {
                cond,
                when_true,
                when_false,
            } => {
                stack.push(*cond);
                stack.push(*when_true);
                stack.push(*when_false);
            }
            SigNode::Delay { input, delay, .. } => {
                stack.push(*input);
                stack.push(*delay);
            }
            SigNode::RdTable { index, .. } => {
                // Note: do NOT traverse into `tables[table].init_expr`!
                stack.push(*index);
            }
            _ => {}
        }
    }

    // Any node not in `runtime` (i.e. only used by `rdtable` init_expr) is table-init-only.
    (0..graph.nodes.len())
        .map(SigId)
        .filter(|id| !runtime.contains(id))
        .collect()
}

// ---------------------------------------------------------------------------
// Pass 3: Conservative interval inference & delay/table/tap planning
// ---------------------------------------------------------------------------

fn infer_intervals(graph: &SignalGraph, program: &Program) -> Vec<Interval> {
    super::interval_fixpoint::infer_intervals_fixpoint(graph, program, false)
}

fn infer_hard_intervals(graph: &SignalGraph, program: &Program) -> Vec<Interval> {
    super::interval_fixpoint::infer_intervals_fixpoint(graph, program, true)
}

fn push_loc_error(
    program: &Program,
    diags: &mut Vec<Diagnostic>,
    loc: Loc,
    code: &str,
    message: String,
) {
    let file = program
        .module_ids
        .get(loc.module)
        .cloned()
        .unwrap_or_default();
    diags.push(Diagnostic {
        file,
        line: loc.line,
        column: loc.column,
        end_line: loc.line,
        end_column: loc.column,
        start_offset: 0,
        end_offset: 0,
        severity: Severity::Error,
        code: Some(code.to_string()),
        message,
        related: Vec::new(),
    });
}

fn plan_delays(
    graph: &SignalGraph,
    intervals: &[Interval],
    hard_intervals: &[Interval],
    allow_elision: bool,
    _ring_slack: usize,
    program: &Program,
    diags: &mut Vec<Diagnostic>,
    out: &mut Vec<DelayPlan>,
) -> bool {
    let mut ok = true;

    // Map `rec_group.next[lane]` -> `(group, lane)` so `delay(rec_next, 1)` can share the rec state!
    let mut rec_next_map: HashMap<SigId, (RecGroupId, usize)> = HashMap::new();
    for rg in &graph.rec_groups {
        for (lane, &nid) in rg.next.iter().enumerate() {
            rec_next_map.insert(nid, (rg.id, lane));
        }
    }

    for (i, node) in graph.nodes.iter().enumerate() {
        let SigNode::Delay {
            input,
            delay,
            max_samples,
            pre_saturated,
            loc,
        } = node
        else {
            continue;
        };
        let iv = intervals[delay.0];

        // Reject statically negative delays.
        if iv.is_finite_bounded() && iv.max < 0.0 {
            push_loc_error(
                program,
                diags,
                *loc,
                "functional-negative-delay",
                format!(
                    "delay length is statically negative (interval [{}, {}])",
                    iv.min, iv.max
                ),
            );
            ok = false;
            continue;
        }
        if max_samples.is_none() && iv.is_finite_bounded() && iv.min < 0.0 {
            push_loc_error(
                program,
                diags,
                *loc,
                "functional-negative-delay",
                format!(
                    "delay length can be negative (interval [{}, {}]) without an explicit `maxSamples` cap",
                    iv.min, iv.max
                ),
            );
            ok = false;
            continue;
        }

        let hard_iv = hard_intervals[delay.0];
        let max_delay = match max_samples {
            Some(m) => *m,
            None => {
                if !iv.is_finite_bounded() {
                    push_loc_error(
                        program,
                        diags,
                        *loc,
                        "functional-unbounded-delay",
                        "delay length has no provable finite upper bound; pass an explicit compile-time `maxSamples` cap or clamp to a constant upper bound".to_string(),
                    );
                    ok = false;
                    continue;
                }
                let upper = iv.max.trunc();
                if upper < 0.0 || upper > (MAX_DELAY_SAMPLES_HARD as f64) {
                    push_loc_error(
                        program,
                        diags,
                        *loc,
                        "functional-unbounded-delay",
                        format!(
                            "inferred delay upper bound ({upper}) exceeds compiler limit ({MAX_DELAY_SAMPLES_HARD})"
                        ),
                    );
                    ok = false;
                    continue;
                }
                upper as usize
            }
        };

        let storage_max = if allow_elision && hard_iv.is_finite_bounded() && hard_iv.max >= 0.0 {
            let tight = hard_iv.max.ceil();
            if tight.is_finite() && tight <= (max_delay as f64) {
                max_delay.min(tight as usize)
            } else {
                max_delay
            }
        } else {
            max_delay
        };

        let is_const_one = matches!(graph.node(*delay), SigNode::Const(v) if saturate_index_f64(*v, max_delay) == 1);
        let shared_rec = if allow_elision && max_delay == 1 && is_const_one {
            rec_next_map.get(input).copied()
        } else {
            None
        };

        let storage = if shared_rec.is_some() || storage_max == 0 {
            DelayStorage::Zero
        } else if storage_max == 1 {
            DelayStorage::Scalar1
        } else if storage_max == 2 {
            DelayStorage::Scalar2
        } else if storage_max <= SHIFT_ARRAY_MAX {
            DelayStorage::ShiftArray(storage_max)
        } else {
            // Allocate exact power-of-two capacity >= storage_max + 1 (every emitted delay path
            // writes `iota` and reads `(iota - d) & mask` for `d <= storage_max`, requiring only
            // `storage_max + 1` live slots with zero overwrite hazard).
            let needed = storage_max.saturating_add(1).max(2);
            let cap = needed.checked_next_power_of_two().unwrap_or(usize::MAX);
            if cap > MAX_DELAY_SAMPLES_HARD * 2 {
                push_loc_error(
                    program,
                    diags,
                    *loc,
                    "functional-unbounded-delay",
                    format!("delay ring buffer capacity ({cap}) exceeds compiler limits"),
                );
                ok = false;
                continue;
            }
            DelayStorage::RingBuffer { cap, mask: cap - 1 }
        };

        let elide_saturation = allow_elision
            && (*pre_saturated || hard_iv.proven_in_index_range_for_elision(max_delay));

        out.push(DelayPlan {
            node: SigId(i),
            max_delay,
            storage,
            elide_saturation,
            shared_rec,
            ring_slack: 0,
        });
    }

    ok
}

fn plan_tables(
    graph: &SignalGraph,
    rates: &[Rate],
    intervals: &[Interval],
    allow_elision: bool,
) -> Vec<RdTablePlan> {
    let mut plans: Vec<RdTablePlan> = graph
        .tables
        .iter()
        .enumerate()
        .map(|(t_idx, td)| RdTablePlan {
            table: t_idx,
            size: td.size,
            node_elide_saturation: Vec::new(),
            init_rate: rates[td.init_expr.0],
        })
        .collect();

    for (i, node) in graph.nodes.iter().enumerate() {
        if let SigNode::RdTable { table, index, .. } = node {
            let size = graph.tables[*table].size;
            let elide = allow_elision
                && size > 0
                && intervals[index.0].proven_in_index_range_for_elision(size - 1);
            plans[*table].node_elide_saturation.push((SigId(i), elide));
        }
    }
    plans
}

fn plan_taps(graph: &SignalGraph, intervals: &[Interval], allow_elision: bool) -> Vec<TapPlan> {
    graph
        .taps
        .iter()
        .enumerate()
        .map(|(tap_index, tap)| {
            let elide = match &tap.kind {
                TapKind::DisplayIndexed { length, index, .. } => {
                    allow_elision
                        && *length > 0
                        && intervals[index.0]
                            .proven_in_index_range_for_elision((*length as usize).saturating_sub(1))
                }
                _ => true,
            };
            TapPlan {
                tap_index,
                elide_bounds_check: elide,
            }
        })
        .collect()
}

fn compute_memory_footprint(
    graph: &SignalGraph,
    delay_plans: &[DelayPlan],
    table_plans: &[RdTablePlan],
    midi_usage: &MidiUsage,
    n_init: usize,
    n_slider: usize,
    n_transport: usize,
    n_mixed: usize,
    program: &Program,
    diags: &mut Vec<Diagnostic>,
) -> Option<(u64, usize)> {
    let mut jsfx_slots: u64 = 0;
    let mut persistent_f64s: usize = 0;

    // RecGroup state slots.
    for rg in &graph.rec_groups {
        persistent_f64s = persistent_f64s.saturating_add(rg.width);
    }

    // Hoisted Init/Block scalar cache slots.
    persistent_f64s = persistent_f64s
        .saturating_add(n_init)
        .saturating_add(n_slider)
        .saturating_add(n_transport)
        .saturating_add(n_mixed);

    // Delay storage.
    for dp in delay_plans {
        let slots: u64 = match dp.storage {
            DelayStorage::Zero => 0,
            DelayStorage::Scalar1 => 1,
            DelayStorage::Scalar2 => 2,
            DelayStorage::ShiftArray(m) => m as u64,
            DelayStorage::RingBuffer { cap, .. } => cap as u64,
        };
        persistent_f64s = persistent_f64s.saturating_add(slots as usize);
        // JSFX stores ShiftArray & RingBuffer in JSFX memory slots (Scalar1/Scalar2 use EEL2 vars).
        let jsfx_del_slots: u64 = match dp.storage {
            DelayStorage::Zero | DelayStorage::Scalar1 | DelayStorage::Scalar2 => 0,
            DelayStorage::ShiftArray(m) => (m + 1).next_power_of_two() as u64,
            DelayStorage::RingBuffer { cap, .. } => cap as u64,
        };
        let Some(next) = jsfx_slots.checked_add(jsfx_del_slots) else {
            push_loc_error(
                program,
                diags,
                Loc {
                    module: program.module_ids.len().saturating_sub(1),
                    line: 1,
                    column: 1,
                },
                "functional-memory-overflow",
                "total functional DSP delay/table memory overflows integer limits".to_string(),
            );
            return None;
        };
        jsfx_slots = next;
    }

    // RdTables.
    for tp in table_plans {
        persistent_f64s = persistent_f64s.saturating_add(tp.size);
        let Some(next) = jsfx_slots.checked_add(tp.size as u64) else {
            push_loc_error(
                program,
                diags,
                Loc {
                    module: program.module_ids.len().saturating_sub(1),
                    line: 1,
                    column: 1,
                },
                "functional-memory-overflow",
                "total functional DSP delay/table memory overflows integer limits".to_string(),
            );
            return None;
        };
        jsfx_slots = next;
    }

    // Functional MIDI state (JSFX memory slots + persistent Rust bytes).
    let midi_slots = midi_usage.jsfx_mem_slots();
    let Some(next) = jsfx_slots.checked_add(midi_slots) else {
        push_loc_error(
            program,
            diags,
            Loc {
                module: program.module_ids.len().saturating_sub(1),
                line: 1,
                column: 1,
            },
            "functional-memory-overflow",
            "total functional DSP delay/table/MIDI memory overflows integer limits".to_string(),
        );
        return None;
    };
    jsfx_slots = next;

    // FFT spectral analysis taps (ring, window, smoothed, and single-block aligned work buffer).
    for tap in &graph.taps {
        if let TapKind::DisplayFftMagnitude { size, .. } = &tap.kind {
            let sz = *size;
            // Rust persistent state: ring(sz) + window(sz) + fft_re(sz/2) + fft_im(sz/2) + smoothed(sz/2).
            persistent_f64s = persistent_f64s.saturating_add(sz * 3 + sz / 2);
            // JSFX memory: ring(sz) + window(sz) + smoothed(sz/2) + aligned work(sz + worst-case sz pad).
            let fft_jsfx_slots = (sz as u64) * 4 + (sz as u64) / 2;
            let Some(next) = jsfx_slots.checked_add(fft_jsfx_slots) else {
                push_loc_error(
                    program,
                    diags,
                    tap.loc,
                    "functional-memory-overflow",
                    "total functional DSP FFT memory overflows integer limits".to_string(),
                );
                return None;
            };
            jsfx_slots = next;
        }
    }

    // Referenced AudioAsset payloads loaded into JSFX RAM in `@init`.
    let mut used_assets: HashSet<usize> = HashSet::new();
    for node in &graph.nodes {
        if let SigNode::AudioTable { asset, .. } = node {
            used_assets.insert(*asset);
        }
    }
    for aid in used_assets {
        if let Some(def) = program.audio_assets.get(aid) {
            let slots = (def.frames as u64).saturating_mul(def.channels as u64);
            let Some(next) = jsfx_slots.checked_add(slots) else {
                push_loc_error(
                    program,
                    diags,
                    def.loc,
                    "functional-memory-overflow",
                    "total functional DSP audio asset memory overflows integer limits".to_string(),
                );
                return None;
            };
            jsfx_slots = next;
        }
    }

    if jsfx_slots > MAX_TOTAL_DELAY_SLOTS {
        push_loc_error(
            program,
            diags,
            Loc {
                module: program.module_ids.len().saturating_sub(1),
                line: 1,
                column: 1,
            },
            "functional-memory-overflow",
            format!("total functional DSP memory ({jsfx_slots} slots) exceeds compiler limit"),
        );
        return None;
    }

    let persistent_bytes = persistent_f64s
        .saturating_mul(std::mem::size_of::<f64>())
        .saturating_add(midi_usage.persistent_state_bytes());
    Some((jsfx_slots, persistent_bytes))
}

// ---------------------------------------------------------------------------
// Pass 4 (Phase 3): Temporal-dependency Tarjan SCC `-vec` + SoA lane packer
// ---------------------------------------------------------------------------

/// Nodes of the temporal dependence graph:
/// - `0..sample_nodes.len()` correspond to `Sample`-rate `SigId`s
/// - `sample_nodes.len()..sample_nodes.len() + rec_groups.len()` correspond to `RecGroup`s
fn build_chunk_schedule(
    graph: &SignalGraph,
    rates: &[Rate],
    delay_plans: &[DelayPlan],
    sample_order: &[SigId],
    midi_usage: &MidiUsage,
    chunk_size: usize,
    fast_math: bool,
) -> ChunkSchedule {
    let n_sample = sample_order.len();
    let n_rec = graph.rec_groups.len();
    let total_v = n_sample + n_rec;

    let mut sig_to_v: HashMap<SigId, usize> = HashMap::with_capacity(n_sample);
    for (i, &sid) in sample_order.iter().enumerate() {
        sig_to_v.insert(sid, i);
    }

    let delay_map: HashMap<SigId, &DelayPlan> =
        delay_plans.iter().map(|dp| (dp.node, dp)).collect();

    // Directed edge `u -> v` means `u` MUST execute before `v` (or in the same SCC).
    let mut adj: Vec<Vec<usize>> = vec![Vec::new(); total_v];

    for (v_idx, &sid) in sample_order.iter().enumerate() {
        match graph.node(sid) {
            SigNode::Unary(_, a) | SigNode::Math1(_, a) | SigNode::RdTable { index: a, .. } => {
                if let Some(&u) = sig_to_v.get(a) {
                    adj[u].push(v_idx);
                }
            }
            SigNode::Binary(_, a, b)
            | SigNode::Math2(_, a, b)
            | SigNode::AudioTable {
                frame: a,
                channel: b,
                ..
            } => {
                if let Some(&u) = sig_to_v.get(a) {
                    adj[u].push(v_idx);
                }
                if let Some(&u) = sig_to_v.get(b) {
                    adj[u].push(v_idx);
                }
            }
            SigNode::Select {
                cond,
                when_true,
                when_false,
            } => {
                for s in [cond, when_true, when_false] {
                    if let Some(&u) = sig_to_v.get(s) {
                        adj[u].push(v_idx);
                    }
                }
            }
            SigNode::Delay { input, delay, .. } => {
                if let Some(&u) = sig_to_v.get(input) {
                    adj[u].push(v_idx);
                }
                if let Some(&u) = sig_to_v.get(delay) {
                    adj[u].push(v_idx);
                }
                if let Some(dp) = delay_map.get(&sid)
                    && let Some((rg, _)) = dp.shared_rec
                {
                    // Bidirectional temporal edge forces the shared `z1` read and its backing
                    // feedback state update into the same per-sample SCC.
                    adj[v_idx].push(n_sample + rg.0);
                    adj[n_sample + rg.0].push(v_idx);
                }
            }
            SigNode::RecPrev { group, .. } => {
                // Bidirectional temporal edge forces every `RecPrev` read (even one whose
                // consumers do not feed back into `group.next`, e.g. after RecGroup CSE)
                // into the same per-sample SCC as its backing `RecGroup` state update.
                let rec_v = n_sample + group.0;
                adj[v_idx].push(rec_v);
                adj[rec_v].push(v_idx);
            }
            _ => {}
        }
    }

    // Feedback back-edges: `next[lane] -> RecGroup`.
    for (g_idx, rg) in graph.rec_groups.iter().enumerate() {
        let rec_v = n_sample + g_idx;
        for &next_id in &rg.next {
            if let Some(&u) = sig_to_v.get(&next_id) {
                adj[u].push(rec_v);
            }
        }
    }

    // Tarjan's Strongly Connected Components algorithm.
    let sccs = tarjan_scc(total_v, &adj);

    // Map each vertex to its SCC id and build the condensed DAG (topological order!).
    let mut comp_of = vec![0usize; total_v];
    for (cid, comp) in sccs.iter().enumerate() {
        for &v in comp {
            comp_of[v] = cid;
        }
    }

    let n_comp = sccs.len();
    let mut comp_succ: Vec<Vec<usize>> = vec![Vec::new(); n_comp];
    let mut comp_indeg = vec![0usize; n_comp];
    let mut seen_edge = HashSet::new();
    for u in 0..total_v {
        let cu = comp_of[u];
        for &v in &adj[u] {
            let cv = comp_of[v];
            if cu != cv && seen_edge.insert((cu, cv)) {
                comp_succ[cu].push(cv);
                comp_indeg[cv] += 1;
            }
        }
    }

    // Classify each SCC: recursive (contains a RecGroup or a stateful Delay) vs stateless.
    let mut comp_recs: Vec<Vec<RecGroupId>> = vec![Vec::new(); n_comp];
    let mut comp_nodes: Vec<Vec<SigId>> = vec![Vec::new(); n_comp];
    let mut comp_is_recursive = vec![false; n_comp];

    for (cid, comp) in sccs.iter().enumerate() {
        let mut nodes = Vec::new();
        let mut recs = Vec::new();
        for &v in comp {
            if v < n_sample {
                let sid = sample_order[v];
                nodes.push(sid);
                if let SigNode::Delay { .. } = graph.node(sid)
                    && delay_map
                        .get(&sid)
                        .is_some_and(|dp| dp.storage != DelayStorage::Zero)
                {
                    comp_is_recursive[cid] = true;
                }
            } else {
                recs.push(RecGroupId(v - n_sample));
                comp_is_recursive[cid] = true;
            }
        }
        // Keep internal nodes in deterministic topological DAG order (SigId order).
        nodes.sort_unstable();
        recs.sort_unstable();
        comp_nodes[cid] = nodes;
        comp_recs[cid] = recs;
    }

    // Level-aware topological scheduler:
    // 1. Drain all ready stateless SCCs and fuse adjacent stateless SCCs into vectorizable `StatelessChunk` loops!
    // 2. When ready recursive SCCs exist, group structurally isomorphic independent recursive SCCs
    //    into parallel-lane SoA groups (`width` in {8, 4, 2})!
    let mut ready_stateless: VecDeque<usize> = VecDeque::new();
    let mut ready_recursive: Vec<usize> = Vec::new();
    for cid in 0..n_comp {
        if comp_indeg[cid] == 0 {
            if comp_is_recursive[cid] {
                ready_recursive.push(cid);
            } else {
                ready_stateless.push_back(cid);
            }
        }
    }
    ready_recursive.sort_unstable();

    let mut stages: Vec<LoopStage> = Vec::new();
    let mut soa_groups: Vec<SoaLaneGroup> = Vec::new();

    while !ready_stateless.is_empty() || !ready_recursive.is_empty() {
        // First collect a maximal batch of ready stateless nodes into one vectorizable chunk loop.
        if !ready_stateless.is_empty() {
            let mut batch_nodes: Vec<SigId> = Vec::new();
            while let Some(cid) = ready_stateless.pop_front() {
                batch_nodes.extend(comp_nodes[cid].iter().copied());
                for &succ in &comp_succ[cid] {
                    comp_indeg[succ] -= 1;
                    if comp_indeg[succ] == 0 {
                        if comp_is_recursive[succ] {
                            ready_recursive.push(succ);
                        } else {
                            ready_stateless.push_back(succ);
                        }
                    }
                }
            }
            if !batch_nodes.is_empty() {
                batch_nodes.sort_unstable();
                stages.push(LoopStage::StatelessChunk { nodes: batch_nodes });
            }
            ready_recursive.sort_unstable();
            continue;
        }

        // Now schedule ready recursive SCCs — matching structurally isomorphic independent lanes for SoA!
        let batch = std::mem::take(&mut ready_recursive);
        let mut by_shape: HashMap<String, Vec<usize>> = HashMap::new();
        let mut shape_order: Vec<String> = Vec::new();

        for &cid in &batch {
            let fp = recursive_scc_fingerprint(graph, &comp_nodes[cid], &comp_recs[cid], &delay_map);
            if !by_shape.contains_key(&fp) {
                shape_order.push(fp.clone());
            }
            by_shape.entry(fp).or_default().push(cid);
        }

        for fp in shape_order {
            let cids = by_shape.remove(&fp).unwrap_or_default();
            let mut offset = 0;
            // Pack into largest power-of-two lane groups (8, 4, 2) whenever >= 2 isomorphic SCCs exist
            // and the SCC has actual nodes & state to benefit from SoA.
            while offset < cids.len() {
                let rem = cids.len() - offset;
                let lane_w = if rem >= 8 {
                    8
                } else if rem >= 4 {
                    4
                } else if rem >= 2 {
                    2
                } else {
                    1
                };
                if lane_w >= 2
                    && can_pack_soa_group(
                        graph,
                        &cids[offset..offset + lane_w],
                        &comp_nodes,
                        &comp_recs,
                        &delay_map,
                    )
                {
                    let slice = &cids[offset..offset + lane_w];
                    let group = build_soa_group(
                        graph,
                        slice,
                        &comp_nodes,
                        &comp_recs,
                        &delay_map,
                    );
                    let mut all_recs = Vec::new();
                    for &cid in slice {
                        all_recs.extend(comp_recs[cid].iter().copied());
                    }
                    soa_groups.push(group.clone());
                    stages.push(LoopStage::SoaLanes {
                        group,
                        rec_groups: all_recs,
                    });
                    for &cid in slice {
                        release_scc(
                            cid,
                            &comp_succ,
                            &mut comp_indeg,
                            &comp_is_recursive,
                            &mut ready_stateless,
                            &mut ready_recursive,
                        );
                    }
                    offset += lane_w;
                } else {
                    let cid = cids[offset];
                    if !comp_nodes[cid].is_empty() || !comp_recs[cid].is_empty() {
                        stages.push(LoopStage::RecursiveScc {
                            nodes: comp_nodes[cid].clone(),
                            rec_groups: comp_recs[cid].clone(),
                        });
                    }
                    release_scc(
                        cid,
                        &comp_succ,
                        &mut comp_indeg,
                        &comp_is_recursive,
                        &mut ready_stateless,
                        &mut ready_recursive,
                    );
                    offset += 1;
                }
            }
        }
        ready_recursive.sort_unstable();
    }

    // Append a final Taps stage if there are any panel tap sinks.
    if !graph.taps.is_empty() {
        stages.push(LoopStage::Taps {
            tap_indices: (0..graph.taps.len()).collect(),
        });
    }

    // Opt-in `FastMath` stage upgrades:
    //  1) Automatic Lookahead-4 Hillis-Steele for 1..=2 channel delay-free 1-pole IIR stages.
    //  2) Automatic Lookahead-4 Block-State-Space for 1..=2 channel delay-free 2-state biquads/SVFs.
    //  3) Automatic Linear State-Space normalization (+ post-stage linear output fusion) for `SoaLanes`.
    //  4) Dead-node pruning for upstream `StatelessChunk` pre-multiplies folded into Lookahead stages.
    if fast_math {
        upgrade_lookahead_1p_stages(graph, rates, delay_plans, &mut stages);
        upgrade_lookahead_bq_stages(graph, rates, delay_plans, &mut stages);
        upgrade_soa_linear_state_space(graph, rates, &mut stages);
        prune_dead_stateless_stages(graph, rates, &mut stages);
    }

    // Rebuild `soa_groups` 1:1 from surviving `LoopStage::SoaLanes` stages.
    soa_groups.clear();
    for stage in &stages {
        if let LoopStage::SoaLanes { group, .. } = stage {
            soa_groups.push(group.clone());
        }
    }

    // Determine which `Sample`-rate nodes cross stage boundaries (or feed `outputs` / `taps`)
    // and therefore need chunk scratch buffers `[f64; chunk_size]`.
    let mut node_stage: HashMap<SigId, usize> = HashMap::new();
    for (s_idx, stage) in stages.iter().enumerate() {
        match stage {
            LoopStage::StatelessChunk { nodes } | LoopStage::RecursiveScc { nodes, .. } => {
                for &sid in nodes {
                    node_stage.insert(sid, s_idx);
                }
            }
            LoopStage::SoaLanes { group, .. } => {
                for lane in &group.lane_nodes {
                    for &sid in lane {
                        node_stage.insert(sid, s_idx);
                    }
                }
                if let Some(lss) = &group.linear_ss
                    && let Some((_, post_roots)) = &lss.fused_output
                {
                    for &sid in post_roots {
                        node_stage.insert(sid, s_idx);
                    }
                }
            }
            LoopStage::Lookahead1p { channels } => {
                for ch in channels {
                    node_stage.insert(ch.output_node, s_idx);
                }
            }
            LoopStage::LookaheadBq { channels } => {
                for ch in channels {
                    for sid in ch.output_nodes() {
                        node_stage.insert(sid, s_idx);
                    }
                }
            }
            LoopStage::Taps { .. } => {}
        }
    }

    let mut need_scratch = collect_root_scratch_nodes(graph, rates);
    // Cross-stage dependencies: any sample-rate node read by a DIFFERENT stage needs scratch.
    for (s_idx, stage) in stages.iter().enumerate() {
        match stage {
            LoopStage::StatelessChunk { nodes } | LoopStage::RecursiveScc { nodes, .. } => {
                for &sid in nodes {
                    for dep in direct_sig_deps(graph.node(sid)) {
                        if rates[dep.0] == Rate::Sample
                            && !matches!(graph.node(dep), SigNode::Input(_) | SigNode::Midi(_))
                            && node_stage.get(&dep).copied() != Some(s_idx)
                        {
                            need_scratch.insert(dep);
                        }
                    }
                }
            }
            LoopStage::SoaLanes { group, .. } => {
                if let Some(lss) = &group.linear_ss {
                    if let Some(in_sigs) = &lss.input_sigs {
                        for &dep in in_sigs {
                            if rates[dep.0] == Rate::Sample
                                && !matches!(graph.node(dep), SigNode::Input(_) | SigNode::Midi(_))
                                && node_stage.get(&dep).copied() != Some(s_idx)
                            {
                                need_scratch.insert(dep);
                            }
                        }
                    }
                } else {
                    for sid in group.lane_nodes.iter().flatten().copied() {
                        for dep in direct_sig_deps(graph.node(sid)) {
                            if rates[dep.0] == Rate::Sample
                                && !matches!(graph.node(dep), SigNode::Input(_) | SigNode::Midi(_))
                                && node_stage.get(&dep).copied() != Some(s_idx)
                            {
                                need_scratch.insert(dep);
                            }
                        }
                    }
                }
            }
            LoopStage::Lookahead1p { channels } => {
                for ch in channels {
                    let dep = ch.src_node;
                    if rates[dep.0] == Rate::Sample
                        && !matches!(graph.node(dep), SigNode::Input(_) | SigNode::Midi(_))
                        && node_stage.get(&dep).copied() != Some(s_idx)
                    {
                        need_scratch.insert(dep);
                    }
                }
            }
            LoopStage::LookaheadBq { channels } => {
                for ch in channels {
                    let dep = ch.src_node;
                    if rates[dep.0] == Rate::Sample
                        && !matches!(graph.node(dep), SigNode::Input(_) | SigNode::Midi(_))
                        && node_stage.get(&dep).copied() != Some(s_idx)
                    {
                        need_scratch.insert(dep);
                    }
                }
            }
            LoopStage::Taps { .. } => {}
        }
    }

    let mut scratch_nodes: Vec<SigId> = need_scratch.into_iter().collect();
    scratch_nodes.sort_unstable();

    let total_scratch_bytes = scratch_nodes
        .len()
        .saturating_add(midi_usage.distinct_signals.len())
        .saturating_mul(chunk_size)
        .saturating_mul(std::mem::size_of::<f64>());
    let scratch_on_stack = total_scratch_bytes <= STACK_SCRATCH_CAP_BYTES;
    let (stack_scratch_bytes, heap_scratch_bytes) = if scratch_on_stack {
        (total_scratch_bytes, 0)
    } else {
        (0, total_scratch_bytes)
    };

    ChunkSchedule {
        chunk_size,
        stages,
        scratch_nodes,
        scratch_on_stack,
        stack_scratch_bytes,
        heap_scratch_bytes,
        soa_groups,
    }
}

fn release_scc(
    cid: usize,
    comp_succ: &[Vec<usize>],
    comp_indeg: &mut [usize],
    comp_is_recursive: &[bool],
    ready_stateless: &mut VecDeque<usize>,
    ready_recursive: &mut Vec<usize>,
) {
    for &succ in &comp_succ[cid] {
        comp_indeg[succ] -= 1;
        if comp_indeg[succ] == 0 {
            if comp_is_recursive[succ] {
                ready_recursive.push(succ);
            } else {
                ready_stateless.push_back(succ);
            }
        }
    }
}

fn direct_sig_deps(node: &SigNode) -> Vec<SigId> {
    match node {
        SigNode::Unary(_, a) | SigNode::Math1(_, a) | SigNode::RdTable { index: a, .. } => {
            vec![*a]
        }
        SigNode::Binary(_, a, b)
        | SigNode::Math2(_, a, b)
        | SigNode::AudioTable {
            frame: a,
            channel: b,
            ..
        } => vec![*a, *b],
        SigNode::Select {
            cond,
            when_true,
            when_false,
        } => vec![*cond, *when_true, *when_false],
        SigNode::Delay { input, delay, .. } => vec![*input, *delay],
        _ => Vec::new(),
    }
}

/// Computes a structural shape fingerprint for a recursive SCC so isomorphic independent lanes
/// (stereo filter pairs, 1-to-N fanned-out filter banks like `.split(4).map(resonator).merge(2)`)
/// match identically regardless of channel-specific inputs or lane-specific Const/Init/Block params.
fn recursive_scc_fingerprint(
    graph: &SignalGraph,
    nodes: &[SigId],
    recs: &[RecGroupId],
    delay_map: &HashMap<SigId, &DelayPlan>,
) -> String {
    let mut local_idx: HashMap<SigId, usize> = HashMap::with_capacity(nodes.len());
    for (i, &sid) in nodes.iter().enumerate() {
        local_idx.insert(sid, i);
    }
    let mut rec_idx: HashMap<RecGroupId, usize> = HashMap::with_capacity(recs.len());
    for (i, &rg) in recs.iter().enumerate() {
        rec_idx.insert(rg, i);
    }

    let operand_tag = |sid: SigId| -> String {
        if let Some(&li) = local_idx.get(&sid) {
            format!("L{li}")
        } else {
            "EXT".to_string()
        }
    };

    let mut out = format!("N{}:R{}:", nodes.len(), recs.len());
    for &sid in nodes {
        match graph.node(sid) {
            SigNode::Unary(op, a) => {
                out.push_str(&format!("U({op:?},{});", operand_tag(*a)));
            }
            SigNode::Binary(op, a, b) => {
                out.push_str(&format!(
                    "B({op:?},{},{});",
                    operand_tag(*a),
                    operand_tag(*b)
                ));
            }
            SigNode::Math1(f, a) => {
                out.push_str(&format!("M1({f:?},{});", operand_tag(*a)));
            }
            SigNode::Math2(f, a, b) => {
                out.push_str(&format!(
                    "M2({f:?},{},{});",
                    operand_tag(*a),
                    operand_tag(*b)
                ));
            }
            SigNode::Select {
                cond,
                when_true,
                when_false,
            } => {
                out.push_str(&format!(
                    "SEL({},{},{});",
                    operand_tag(*cond),
                    operand_tag(*when_true),
                    operand_tag(*when_false)
                ));
            }
            SigNode::Delay { input, delay, .. } => {
                let st = delay_map.get(&sid).map(|d| d.storage);
                let max_d = delay_map.get(&sid).map(|d| d.max_delay);
                let elide = delay_map.get(&sid).map(|d| d.elide_saturation);
                let is_c1 = matches!(graph.node(*delay), SigNode::Const(v) if *v == 1.0);
                out.push_str(&format!(
                    "D({},{},{st:?},{max_d:?},{elide:?},{is_c1});",
                    operand_tag(*input),
                    operand_tag(*delay)
                ));
            }
            SigNode::RecPrev { group, lane } => {
                let gi = rec_idx.get(group).copied().unwrap_or(usize::MAX);
                out.push_str(&format!("RP({gi},{lane});"));
            }
            SigNode::RdTable { table, index, .. } => {
                out.push_str(&format!("RT({table},{});", operand_tag(*index)));
            }
            SigNode::AudioTable {
                asset,
                frame,
                channel,
                ..
            } => {
                out.push_str(&format!(
                    "AT({asset},{},{});",
                    operand_tag(*frame),
                    operand_tag(*channel)
                ));
            }
            other => {
                out.push_str(&format!("O({:?});", std::mem::discriminant(other)));
            }
        }
    }
    for &rg in recs {
        let g = &graph.rec_groups[rg.0];
        out.push_str(&format!("RG({}", g.width));
        for &n in &g.next {
            out.push(',');
            out.push_str(&operand_tag(n));
        }
        out.push_str(");");
    }
    out
}

fn can_pack_soa_group(
    graph: &SignalGraph,
    cids: &[usize],
    comp_nodes: &[Vec<SigId>],
    comp_recs: &[Vec<RecGroupId>],
    delay_map: &HashMap<SigId, &DelayPlan>,
) -> bool {
    if cids.len() < 2 {
        return false;
    }
    let first_nodes = &comp_nodes[cids[0]];
    if first_nodes.is_empty() {
        return false;
    }
    // Check that every delay in the SCC is scalar/shift/ring compatible for lockstep SoA.
    // (Skip `DelayStorage::Zero` shared-rec delays or non-matching delay storages — fingerprint already checks storage!)
    for &cid in cids {
        if comp_nodes[cid].len() != first_nodes.len()
            || comp_recs[cid].len() != comp_recs[cids[0]].len()
        {
            return false;
        }
        for (step, &sid) in comp_nodes[cid].iter().enumerate() {
            if let SigNode::Delay { .. } = graph.node(sid)
                && let Some(dp) = delay_map.get(&sid)
            {
                if dp.shared_rec.is_some() {
                    return false;
                }
                if let Some(dp0) = delay_map.get(&first_nodes[step])
                    && (dp.storage != dp0.storage
                        || dp.max_delay != dp0.max_delay
                        || dp.elide_saturation != dp0.elide_saturation)
                {
                    return false;
                }
            }
        }
    }
    true
}

fn build_soa_group(
    graph: &SignalGraph,
    cids: &[usize],
    comp_nodes: &[Vec<SigId>],
    comp_recs: &[Vec<RecGroupId>],
    delay_map: &HashMap<SigId, &DelayPlan>,
) -> SoaLaneGroup {
    let width = cids.len();
    let lane_nodes: Vec<Vec<SigId>> = cids.iter().map(|&cid| comp_nodes[cid].clone()).collect();

    // Collect aligned RecGroup (group, lane) slots across lanes.
    let mut lane_rec_states: Vec<Vec<(RecGroupId, usize)>> = Vec::new();
    let n_recs = comp_recs[cids[0]].len();
    for r_pos in 0..n_recs {
        let g_width = graph.rec_groups[comp_recs[cids[0]][r_pos].0].width;
        for rl in 0..g_width {
            let slot: Vec<(RecGroupId, usize)> =
                cids.iter().map(|&cid| (comp_recs[cid][r_pos], rl)).collect();
            lane_rec_states.push(slot);
        }
    }

    // Collect aligned Delay nodes across lanes.
    let mut lane_delays: Vec<Vec<SigId>> = Vec::new();
    for step in 0..lane_nodes[0].len() {
        let sid0 = lane_nodes[0][step];
        if matches!(graph.node(sid0), SigNode::Delay { .. })
            && delay_map
                .get(&sid0)
                .is_some_and(|dp| dp.storage != DelayStorage::Zero)
        {
            let aligned: Vec<SigId> = lane_nodes.iter().map(|ln| ln[step]).collect();
            lane_delays.push(aligned);
        }
    }

    SoaLaneGroup {
        width,
        lane_nodes,
        lane_rec_states,
        lane_delays,
        linear_ss: None,
    }
}

fn collect_root_scratch_nodes(graph: &SignalGraph, rates: &[Rate]) -> HashSet<SigId> {
    let mut need_scratch: HashSet<SigId> = HashSet::new();
    for &o in &graph.outputs {
        if rates[o.0] == Rate::Sample
            && !matches!(graph.node(o), SigNode::Input(_) | SigNode::Midi(_))
        {
            need_scratch.insert(o);
        }
    }
    if let Some((gr, _)) = graph.report.gain_reduction_db
        && rates[gr.0] == Rate::Sample
        && !matches!(graph.node(gr), SigNode::Input(_) | SigNode::Midi(_))
    {
        need_scratch.insert(gr);
    }
    for tap in &graph.taps {
        match &tap.kind {
            TapKind::Meter { signal, .. } | TapKind::DisplayRing { signal, .. } => {
                if rates[signal.0] == Rate::Sample
                    && !matches!(graph.node(*signal), SigNode::Input(_) | SigNode::Midi(_))
                {
                    need_scratch.insert(*signal);
                }
            }
            TapKind::DisplayIndexed { index, signal, .. } => {
                for s in [*index, *signal] {
                    if rates[s.0] == Rate::Sample
                        && !matches!(graph.node(s), SigNode::Input(_) | SigNode::Midi(_))
                    {
                        need_scratch.insert(s);
                    }
                }
            }
            TapKind::DisplayFftMagnitude {
                signal, smoothing, ..
            } => {
                for s in [*signal, *smoothing] {
                    if rates[s.0] == Rate::Sample
                        && !matches!(graph.node(s), SigNode::Input(_) | SigNode::Midi(_))
                    {
                        need_scratch.insert(s);
                    }
                }
            }
        }
    }
    need_scratch
}

fn compute_escaping_nodes(
    graph: &SignalGraph,
    rates: &[Rate],
    stages: &[LoopStage],
) -> HashSet<SigId> {
    let mut node_stage: HashMap<SigId, usize> = HashMap::new();
    for (s_idx, stage) in stages.iter().enumerate() {
        match stage {
            LoopStage::StatelessChunk { nodes } | LoopStage::RecursiveScc { nodes, .. } => {
                for &sid in nodes {
                    node_stage.insert(sid, s_idx);
                }
            }
            LoopStage::SoaLanes { group, .. } => {
                for lane in &group.lane_nodes {
                    for &sid in lane {
                        node_stage.insert(sid, s_idx);
                    }
                }
                if let Some(lss) = &group.linear_ss
                    && let Some((_, post_roots)) = &lss.fused_output
                {
                    for &sid in post_roots {
                        node_stage.insert(sid, s_idx);
                    }
                }
            }
            LoopStage::Lookahead1p { channels } => {
                for ch in channels {
                    node_stage.insert(ch.output_node, s_idx);
                }
            }
            LoopStage::LookaheadBq { channels } => {
                for ch in channels {
                    for sid in ch.output_nodes() {
                        node_stage.insert(sid, s_idx);
                    }
                }
            }
            LoopStage::Taps { .. } => {}
        }
    }
    let mut escaping = collect_root_scratch_nodes(graph, rates);
    for (s_idx, stage) in stages.iter().enumerate() {
        match stage {
            LoopStage::StatelessChunk { nodes } | LoopStage::RecursiveScc { nodes, .. } => {
                for &sid in nodes {
                    for dep in direct_sig_deps(graph.node(sid)) {
                        if node_stage.get(&dep).copied() != Some(s_idx) {
                            escaping.insert(dep);
                        }
                    }
                }
            }
            LoopStage::SoaLanes { group, .. } => {
                for sid in group.lane_nodes.iter().flatten().copied() {
                    for dep in direct_sig_deps(graph.node(sid)) {
                        if node_stage.get(&dep).copied() != Some(s_idx) {
                            escaping.insert(dep);
                        }
                    }
                }
            }
            LoopStage::Lookahead1p { channels } => {
                for ch in channels {
                    if node_stage.get(&ch.src_node).copied() != Some(s_idx) {
                        escaping.insert(ch.src_node);
                    }
                }
            }
            LoopStage::LookaheadBq { channels } => {
                for ch in channels {
                    if node_stage.get(&ch.src_node).copied() != Some(s_idx) {
                        escaping.insert(ch.src_node);
                    }
                }
            }
            LoopStage::Taps { .. } => {}
        }
    }
    escaping
}

/// Upgrades eligible 1..=2 channel delay-free 1-pole IIR stages into `LoopStage::Lookahead1p`
/// (`FastMath` mode only).
fn upgrade_lookahead_1p_stages(
    graph: &SignalGraph,
    rates: &[Rate],
    delay_plans: &[DelayPlan],
    stages: &mut [LoopStage],
) {
    let escaping = compute_escaping_nodes(graph, rates, stages);
    for stage in stages.iter_mut() {
        let matched = match stage {
            LoopStage::RecursiveScc { nodes, rec_groups } => {
                super::lookahead_1p::try_match_stage_lookahead_1p(
                    graph,
                    rates,
                    delay_plans,
                    nodes,
                    rec_groups,
                    &escaping,
                )
            }
            LoopStage::SoaLanes { group, rec_groups } if group.width <= 2 => {
                let flat: Vec<SigId> = group.lane_nodes.iter().flatten().copied().collect();
                super::lookahead_1p::try_match_stage_lookahead_1p(
                    graph,
                    rates,
                    delay_plans,
                    &flat,
                    rec_groups,
                    &escaping,
                )
            }
            _ => None,
        };
        if let Some(channels) = matched {
            *stage = LoopStage::Lookahead1p { channels };
        }
    }
}

/// Upgrades eligible 1..=2 channel delay-free 2-state linear biquad/SVF stages into
/// `LoopStage::LookaheadBq` (optionally fusing linear output nodes from an immediately-following
/// `StatelessChunk` stage) in `FastMath` mode.
fn upgrade_lookahead_bq_stages(
    graph: &SignalGraph,
    rates: &[Rate],
    delay_plans: &[DelayPlan],
    stages: &mut Vec<LoopStage>,
) {
    let root_reqs = collect_root_scratch_nodes(graph, rates);
    let mut s_idx = 0usize;
    while s_idx < stages.len() {
        let candidate = match &stages[s_idx] {
            LoopStage::RecursiveScc { nodes, rec_groups } if rec_groups.len() == 1 => {
                Some((vec![nodes.clone()], rec_groups.clone()))
            }
            LoopStage::SoaLanes { group, rec_groups }
                if group.width <= 2 && rec_groups.len() == group.width =>
            {
                Some((group.lane_nodes.clone(), rec_groups.clone()))
            }
            _ => None,
        };

        if let Some((lane_node_lists, rec_groups)) = candidate {
            let escaping = compute_escaping_nodes(graph, rates, stages);
            let stage_set: HashSet<SigId> = lane_node_lists.iter().flatten().copied().collect();
            let post_nodes_owned: Option<Vec<SigId>> = match stages.get(s_idx + 1) {
                Some(LoopStage::StatelessChunk { nodes }) => Some(nodes.clone()),
                _ => None,
            };
            // Check if no node of `stages[s_idx]` is read by roots or any stage != s_idx + 1.
            let mut escapes_only_to_post =
                post_nodes_owned.is_some() && !stage_set.iter().any(|sid| root_reqs.contains(sid));
            if escapes_only_to_post {
                for (other_idx, st) in stages.iter().enumerate() {
                    if other_idx == s_idx || other_idx == s_idx + 1 {
                        continue;
                    }
                    let deps: Vec<SigId> = match st {
                        LoopStage::StatelessChunk { nodes }
                        | LoopStage::RecursiveScc { nodes, .. } => nodes
                            .iter()
                            .flat_map(|&sid| direct_sig_deps(graph.node(sid)))
                            .collect(),
                        LoopStage::SoaLanes { group, .. } => group
                            .lane_nodes
                            .iter()
                            .flatten()
                            .flat_map(|&sid| direct_sig_deps(graph.node(sid)))
                            .collect(),
                        LoopStage::Lookahead1p { channels } => {
                            channels.iter().map(|c| c.src_node).collect()
                        }
                        LoopStage::LookaheadBq { channels } => {
                            channels.iter().map(|c| c.src_node).collect()
                        }
                        LoopStage::Taps { .. } => Vec::new(),
                    };
                    if deps.iter().any(|d| stage_set.contains(d)) {
                        escapes_only_to_post = false;
                        break;
                    }
                }
            }

            if let Some((channels, consumed_post)) =
                super::lookahead_bq::try_match_stage_lookahead_bq(
                    graph,
                    rates,
                    delay_plans,
                    &lane_node_lists,
                    &rec_groups,
                    &escaping,
                    post_nodes_owned.as_deref(),
                    escapes_only_to_post,
                )
            {
                stages[s_idx] = LoopStage::LookaheadBq { channels };
                if !consumed_post.is_empty()
                    && let Some(LoopStage::StatelessChunk { nodes }) = stages.get_mut(s_idx + 1)
                {
                    nodes.retain(|id| !consumed_post.contains(id));
                    if nodes.is_empty() {
                        stages.remove(s_idx + 1);
                    }
                }
            }
        }
        s_idx += 1;
    }
}

/// Removes dead pure nodes from `LoopStage::StatelessChunk` stages (e.g. CSE-hoisted `b0 * x`,
/// `b1 * x`, `b2 * x` pre-multiplies whose linear factors were folded directly into
/// `LookaheadBq` / `Lookahead1p` coefficients) and drops empty `StatelessChunk` stages.
fn prune_dead_stateless_stages(
    graph: &SignalGraph,
    rates: &[Rate],
    stages: &mut Vec<LoopStage>,
) {
    let mut live: HashSet<SigId> = collect_root_scratch_nodes(graph, rates);
    for stage in stages.iter_mut().rev() {
        match stage {
            LoopStage::StatelessChunk { nodes } => {
                let mut kept_rev: Vec<SigId> = Vec::with_capacity(nodes.len());
                for &sid in nodes.iter().rev() {
                    if !matches!(
                        graph.node(sid),
                        SigNode::Input(_) | SigNode::Midi(_) | SigNode::Const(_)
                    ) && live.contains(&sid)
                    {
                        kept_rev.push(sid);
                        for dep in direct_sig_deps(graph.node(sid)) {
                            live.insert(dep);
                        }
                    }
                }
                kept_rev.reverse();
                *nodes = kept_rev;
            }
            LoopStage::RecursiveScc { nodes, .. } => {
                for &sid in nodes.iter() {
                    for dep in direct_sig_deps(graph.node(sid)) {
                        live.insert(dep);
                    }
                }
            }
            LoopStage::SoaLanes { group, .. } => {
                if let Some(lss) = &group.linear_ss {
                    if let Some(in_sigs) = &lss.input_sigs {
                        for &dep in in_sigs {
                            live.insert(dep);
                        }
                    }
                } else {
                    for &sid in group.lane_nodes.iter().flatten() {
                        for dep in direct_sig_deps(graph.node(sid)) {
                            live.insert(dep);
                        }
                    }
                }
            }
            LoopStage::Lookahead1p { channels } => {
                for ch in channels.iter() {
                    live.insert(ch.src_node);
                }
            }
            LoopStage::LookaheadBq { channels } => {
                for ch in channels.iter() {
                    live.insert(ch.src_node);
                }
            }
            LoopStage::Taps { .. } => {}
        }
    }
    stages.retain(|st| !matches!(st, LoopStage::StatelessChunk { nodes } if nodes.is_empty()));
}

#[derive(Clone)]
struct VecAffine {
    state: Vec<VecCoeffExpr>,
    input: VecCoeffExpr,
    bias: VecCoeffExpr,
}

impl VecAffine {
    fn pure_coeff(s: usize, c: VecCoeffExpr) -> Self {
        Self {
            state: vec![VecCoeffExpr::Zero; s],
            input: VecCoeffExpr::Zero,
            bias: c.simplify(),
        }
    }

    fn state_var(s: usize, idx: usize) -> Self {
        let mut st = vec![VecCoeffExpr::Zero; s];
        st[idx] = VecCoeffExpr::Const(1.0);
        Self {
            state: st,
            input: VecCoeffExpr::Zero,
            bias: VecCoeffExpr::Zero,
        }
    }

    fn input_var(s: usize) -> Self {
        Self {
            state: vec![VecCoeffExpr::Zero; s],
            input: VecCoeffExpr::Const(1.0),
            bias: VecCoeffExpr::Zero,
        }
    }

    fn as_pure_coeff(&self) -> Option<VecCoeffExpr> {
        if self.input.is_zero() && self.state.iter().all(VecCoeffExpr::is_zero) {
            Some(self.bias.clone())
        } else {
            None
        }
    }

    fn neg(&self) -> Self {
        Self {
            state: self.state.iter().map(|c| c.clone().negate()).collect(),
            input: self.input.clone().negate(),
            bias: self.bias.clone().negate(),
        }
    }

    fn add(&self, rhs: &Self) -> Self {
        Self {
            state: self
                .state
                .iter()
                .zip(&rhs.state)
                .map(|(a, b)| a.clone().add_expr(b.clone()))
                .collect(),
            input: self.input.clone().add_expr(rhs.input.clone()),
            bias: self.bias.clone().add_expr(rhs.bias.clone()),
        }
    }

    fn sub(&self, rhs: &Self) -> Self {
        Self {
            state: self
                .state
                .iter()
                .zip(&rhs.state)
                .map(|(a, b)| a.clone().sub_expr(b.clone()))
                .collect(),
            input: self.input.clone().sub_expr(rhs.input.clone()),
            bias: self.bias.clone().sub_expr(rhs.bias.clone()),
        }
    }

    fn scale(&self, k: &VecCoeffExpr) -> Self {
        Self {
            state: self
                .state
                .iter()
                .map(|c| k.clone().mul_expr(c.clone()))
                .collect(),
            input: k.clone().mul_expr(self.input.clone()),
            bias: k.clone().mul_expr(self.bias.clone()),
        }
    }
}

fn intern_lss_invariant(
    graph: &SignalGraph,
    ids: &[SigId],
    base_invariants: &mut Vec<Vec<SigId>>,
    inv_map: &mut HashMap<Vec<SigId>, usize>,
) -> VecCoeffExpr {
    if let SigNode::Const(v0) = graph.node(ids[0])
        && ids.iter().all(|&id| {
            matches!(graph.node(id), SigNode::Const(v) if v.to_bits() == v0.to_bits())
        })
    {
        return VecCoeffExpr::Const(*v0).simplify();
    }
    if let Some(&slot) = inv_map.get(ids) {
        return VecCoeffExpr::Inv(slot);
    }
    let slot = base_invariants.len();
    let key = ids.to_vec();
    base_invariants.push(key.clone());
    inv_map.insert(key, slot);
    VecCoeffExpr::Inv(slot)
}

/// Attempts to extract normalized `LinearStateSpace` (`s[t] = M s[t-1] + B x[t] + bias_r`)
/// for a multi-stage linear `SoaLaneGroup`, returning both the extracted state-space and the
/// per-step symbolic `VecAffine` table for escaping internal steps.
fn try_extract_soa_lss(
    graph: &SignalGraph,
    rates: &[Rate],
    group: &SoaLaneGroup,
) -> Option<(LinearStateSpace, Vec<VecAffine>)> {
    if !group.lane_delays.is_empty() {
        return None;
    }
    let k = group.width;
    let s = group.lane_rec_states.len();
    let n_steps = group.lane_nodes[0].len();
    // Only normalize multi-stage 2..=3 state linear recurrences (e.g. Cytomic ZDF SVF, biquads).
    if !(2..=3).contains(&s) || n_steps <= s * 2 {
        return None;
    }

    let mut lane_step_map: Vec<HashMap<SigId, usize>> = Vec::with_capacity(k);
    for lane in group.lane_nodes.iter().take(k) {
        let mut m = HashMap::with_capacity(n_steps);
        for (step, &sid) in lane.iter().enumerate() {
            m.insert(sid, step);
        }
        lane_step_map.push(m);
    }

    let mut rec_prev_slot: HashMap<(RecGroupId, usize), usize> = HashMap::with_capacity(s);
    for (slot, lanes) in group.lane_rec_states.iter().enumerate() {
        rec_prev_slot.insert(lanes[0], slot);
    }

    let mut base_invariants: Vec<Vec<SigId>> = Vec::new();
    let mut inv_map: HashMap<Vec<SigId>, usize> = HashMap::new();
    let mut input_sigs: Option<Vec<SigId>> = None;
    let mut step_affines: Vec<VecAffine> = Vec::with_capacity(n_steps);

    let eval_operand =
        |ids: &[SigId],
         step_affines: &[VecAffine],
         base_invariants: &mut Vec<Vec<SigId>>,
         inv_map: &mut HashMap<Vec<SigId>, usize>,
         input_sigs: &mut Option<Vec<SigId>>|
         -> Option<VecAffine> {
            if let Some(&st) = lane_step_map[0].get(&ids[0])
                && (1..k).all(|l| lane_step_map[l].get(&ids[l]) == Some(&st))
            {
                return step_affines.get(st).cloned();
            }
            if ids.iter().all(|&id| rates[id.0] <= Rate::Block) {
                let c = intern_lss_invariant(graph, ids, base_invariants, inv_map);
                return Some(VecAffine::pure_coeff(s, c));
            }
            // Must be a pure external sample-rate vector matching the single input `x[t]`.
            if ids.iter().any(|&id| rates[id.0] != Rate::Sample) {
                return None;
            }
            if let Some(prev) = input_sigs.as_ref() {
                if prev.as_slice() != ids {
                    return None;
                }
            } else {
                *input_sigs = Some(ids.to_vec());
            }
            Some(VecAffine::input_var(s))
        };

    for step in 0..n_steps {
        let s0 = group.lane_nodes[0][step];
        let aff = match graph.node(s0) {
            SigNode::RecPrev { group: rg, lane: rl } => {
                let slot = *rec_prev_slot.get(&(*rg, *rl))?;
                VecAffine::state_var(s, slot)
            }
            SigNode::Unary(UnaryOp::Neg, _) => {
                let a_ids: Vec<SigId> = (0..k)
                    .map(|l| match graph.node(group.lane_nodes[l][step]) {
                        SigNode::Unary(UnaryOp::Neg, a) => *a,
                        _ => unreachable!(),
                    })
                    .collect();
                eval_operand(
                    &a_ids,
                    &step_affines,
                    &mut base_invariants,
                    &mut inv_map,
                    &mut input_sigs,
                )?
                .neg()
            }
            SigNode::Binary(op @ (BinaryOp::Add | BinaryOp::Sub | BinaryOp::Mul), _, _) => {
                let a_ids: Vec<SigId> = (0..k)
                    .map(|l| match graph.node(group.lane_nodes[l][step]) {
                        SigNode::Binary(_, a, _) => *a,
                        _ => unreachable!(),
                    })
                    .collect();
                let b_ids: Vec<SigId> = (0..k)
                    .map(|l| match graph.node(group.lane_nodes[l][step]) {
                        SigNode::Binary(_, _, b) => *b,
                        _ => unreachable!(),
                    })
                    .collect();
                let va = eval_operand(
                    &a_ids,
                    &step_affines,
                    &mut base_invariants,
                    &mut inv_map,
                    &mut input_sigs,
                )?;
                let vb = eval_operand(
                    &b_ids,
                    &step_affines,
                    &mut base_invariants,
                    &mut inv_map,
                    &mut input_sigs,
                )?;
                match op {
                    BinaryOp::Add => va.add(&vb),
                    BinaryOp::Sub => va.sub(&vb),
                    BinaryOp::Mul => {
                        if let Some(ka) = va.as_pure_coeff() {
                            vb.scale(&ka)
                        } else {
                            let kb = vb.as_pure_coeff()?;
                            va.scale(&kb)
                        }
                    }
                    _ => unreachable!(),
                }
            }
            _ => return None,
        };
        step_affines.push(aff);
    }

    let mut mat_m = Vec::with_capacity(s);
    let mut vec_b = Vec::with_capacity(s);
    let mut bias_r = Vec::with_capacity(s);
    for slot in &group.lane_rec_states {
        let nexts: Vec<SigId> = slot
            .iter()
            .map(|&(rg_id, rl)| graph.rec_groups[rg_id.0].next[rl])
            .collect();
        let aff = eval_operand(
            &nexts,
            &step_affines,
            &mut base_invariants,
            &mut inv_map,
            &mut input_sigs,
        )?;
        mat_m.push(aff.state);
        vec_b.push(aff.input);
        bias_r.push(aff.bias);
    }

    let lss = LinearStateSpace {
        base_invariants,
        input_sigs,
        mat_m,
        vec_b,
        bias_r,
        fused_output: None,
        step_outputs: Vec::new(),
    };
    Some((lss, step_affines))
}

/// Attempts to fuse an immediately-following linear `StatelessChunk` output stage (such as
/// Cytomic SVF's `v3o = x - state[1]; state[1] + a2 * state[0] + a3 * v3o`) directly into
/// `lss.fused_output` (`y[t] = C s[t] + D x[t] + bias_y`).
fn try_fuse_lss_post_stage(
    graph: &SignalGraph,
    rates: &[Rate],
    stages: &[LoopStage],
    s_idx: usize,
    group: &SoaLaneGroup,
    lss: &mut LinearStateSpace,
) -> Option<HashSet<SigId>> {
    let LoopStage::StatelessChunk { nodes: post_nodes } = stages.get(s_idx + 1)? else {
        return None;
    };
    let k = group.width;
    let s = group.lane_rec_states.len();

    let soa_node_set: HashSet<SigId> = group.lane_nodes.iter().flatten().copied().collect();
    let post_set: HashSet<SigId> = post_nodes.iter().copied().collect();

    // Map each lane's updated feedback output `rg.next[rl]` -> `(lane_l, state_slot)`.
    let mut rec_next_map: HashMap<SigId, (usize, usize)> = HashMap::new();
    for (slot, lanes) in group.lane_rec_states.iter().enumerate() {
        for (l, &(rg_id, rl)) in lanes.iter().enumerate() {
            let nid = graph.rec_groups[rg_id.0].next[rl];
            if rec_next_map.insert(nid, (l, slot)).is_some() {
                return None;
            }
        }
    }

    // 1. Ensure NO node of `stages[s_idx]` is directly consumed by roots or any stage != s_idx + 1.
    let root_reqs = collect_root_scratch_nodes(graph, rates);
    if soa_node_set.iter().any(|sid| root_reqs.contains(sid)) {
        return None;
    }
    for (other_idx, st) in stages.iter().enumerate() {
        if other_idx == s_idx || other_idx == s_idx + 1 {
            continue;
        }
        let deps_iter: Vec<SigId> = match st {
            LoopStage::StatelessChunk { nodes } | LoopStage::RecursiveScc { nodes, .. } => nodes
                .iter()
                .flat_map(|&sid| direct_sig_deps(graph.node(sid)))
                .collect(),
            LoopStage::SoaLanes { group: g2, .. } => g2
                .lane_nodes
                .iter()
                .flatten()
                .flat_map(|&sid| direct_sig_deps(graph.node(sid)))
                .collect(),
            LoopStage::Lookahead1p { channels } => channels.iter().map(|c| c.src_node).collect(),
            LoopStage::LookaheadBq { channels } => channels.iter().map(|c| c.src_node).collect(),
            LoopStage::Taps { .. } => Vec::new(),
        };
        if deps_iter.iter().any(|d| soa_node_set.contains(d)) {
            return None;
        }
    }
    // Every reference from `post_nodes` into `soa_node_set` MUST be a `rec_next` node.
    for &sid in post_nodes {
        for dep in direct_sig_deps(graph.node(sid)) {
            if soa_node_set.contains(&dep) && !rec_next_map.contains_key(&dep) {
                return None;
            }
        }
    }

    // 2. Find all nodes in `post_nodes` that escape `stages[s_idx + 1]` and trace which SoA lane(s) they use.
    let escaping = compute_escaping_nodes(graph, rates, stages);
    let mut lane_deps_cache: HashMap<SigId, HashSet<usize>> = HashMap::new();
    for &sid in post_nodes {
        let mut lanes = HashSet::new();
        for dep in direct_sig_deps(graph.node(sid)) {
            if let Some(&(l, _)) = rec_next_map.get(&dep) {
                lanes.insert(l);
            } else if let Some(prev) = lane_deps_cache.get(&dep) {
                lanes.extend(prev.iter().copied());
            }
        }
        lane_deps_cache.insert(sid, lanes);
    }

    let mut post_roots_opt: Vec<Option<SigId>> = vec![None; k];
    for &sid in post_nodes {
        if !escaping.contains(&sid) {
            continue;
        }
        let used_lanes = &lane_deps_cache[&sid];
        if used_lanes.is_empty() {
            continue;
        }
        if used_lanes.len() != 1 {
            return None;
        }
        let l = *used_lanes.iter().next().unwrap();
        if post_roots_opt[l].is_some() {
            return None;
        }
        post_roots_opt[l] = Some(sid);
    }
    let post_roots: Vec<SigId> = post_roots_opt.into_iter().collect::<Option<Vec<_>>>()?;

    // 3. Lockstep symbolic affine evaluation from `post_roots[0..K]` backward through `post_nodes`.
    let mut inv_map: HashMap<Vec<SigId>, usize> = lss
        .base_invariants
        .iter()
        .enumerate()
        .map(|(i, v)| (v.clone(), i))
        .collect();
    let mut base_invs_work = lss.base_invariants.clone();
    let mut input_sigs_work = lss.input_sigs.clone();
    let mut consumed_post: HashSet<SigId> = HashSet::new();
    let mut memo: HashMap<Vec<SigId>, VecAffine> = HashMap::new();

    #[allow(clippy::too_many_arguments)]
    fn eval_post_lockstep(
        graph: &SignalGraph,
        rates: &[Rate],
        k: usize,
        s: usize,
        ids: &[SigId],
        post_set: &HashSet<SigId>,
        rec_next_map: &HashMap<SigId, (usize, usize)>,
        base_invs: &mut Vec<Vec<SigId>>,
        inv_map: &mut HashMap<Vec<SigId>, usize>,
        input_sigs: &mut Option<Vec<SigId>>,
        consumed_post: &mut HashSet<SigId>,
        memo: &mut HashMap<Vec<SigId>, VecAffine>,
    ) -> Option<VecAffine> {
        let key = ids.to_vec();
        if let Some(cached) = memo.get(&key) {
            return Some(cached.clone());
        }
        // Check `rec_next` match: all lanes point to `(l, same_slot)`.
        if let Some(&(0, slot0)) = rec_next_map.get(&ids[0])
            && (1..k).all(|l| rec_next_map.get(&ids[l]) == Some(&(l, slot0)))
        {
            let v = VecAffine::state_var(s, slot0);
            memo.insert(key, v.clone());
            return Some(v);
        }
        // Invariant `Rate <= Block`?
        if ids.iter().all(|&id| rates[id.0] <= Rate::Block) {
            let c = intern_lss_invariant(graph, ids, base_invs, inv_map);
            let v = VecAffine::pure_coeff(s, c);
            memo.insert(key, v.clone());
            return Some(v);
        }
        // External sample-rate input `x[t]` (not inside `post_set`)?
        if ids.iter().all(|id| !post_set.contains(id)) {
            if ids.iter().any(|&id| rates[id.0] != Rate::Sample) {
                return None;
            }
            if let Some(prev) = input_sigs.as_ref() {
                if prev.as_slice() != ids {
                    return None;
                }
            } else {
                *input_sigs = Some(ids.to_vec());
            }
            let v = VecAffine::input_var(s);
            memo.insert(key, v.clone());
            return Some(v);
        }
        // Must all belong to `post_set` with isomorphic linear opcodes!
        if !ids.iter().all(|id| post_set.contains(id)) {
            return None;
        }
        for &id in ids {
            consumed_post.insert(id);
        }
        let aff = match graph.node(ids[0]) {
            SigNode::Unary(UnaryOp::Neg, _) => {
                let mut a_ids = Vec::with_capacity(k);
                for &id in ids {
                    let SigNode::Unary(UnaryOp::Neg, a) = graph.node(id) else {
                        return None;
                    };
                    a_ids.push(*a);
                }
                eval_post_lockstep(
                    graph,
                    rates,
                    k,
                    s,
                    &a_ids,
                    post_set,
                    rec_next_map,
                    base_invs,
                    inv_map,
                    input_sigs,
                    consumed_post,
                    memo,
                )?
                .neg()
            }
            SigNode::Binary(op @ (BinaryOp::Add | BinaryOp::Sub | BinaryOp::Mul), _, _) => {
                let mut a_ids = Vec::with_capacity(k);
                let mut b_ids = Vec::with_capacity(k);
                for &id in ids {
                    let SigNode::Binary(op2, a, b) = graph.node(id) else {
                        return None;
                    };
                    if op2 != op {
                        return None;
                    }
                    a_ids.push(*a);
                    b_ids.push(*b);
                }
                let va = eval_post_lockstep(
                    graph,
                    rates,
                    k,
                    s,
                    &a_ids,
                    post_set,
                    rec_next_map,
                    base_invs,
                    inv_map,
                    input_sigs,
                    consumed_post,
                    memo,
                )?;
                let vb = eval_post_lockstep(
                    graph,
                    rates,
                    k,
                    s,
                    &b_ids,
                    post_set,
                    rec_next_map,
                    base_invs,
                    inv_map,
                    input_sigs,
                    consumed_post,
                    memo,
                )?;
                match op {
                    BinaryOp::Add => va.add(&vb),
                    BinaryOp::Sub => va.sub(&vb),
                    BinaryOp::Mul => {
                        if let Some(ka) = va.as_pure_coeff() {
                            vb.scale(&ka)
                        } else {
                            let kb = vb.as_pure_coeff()?;
                            va.scale(&kb)
                        }
                    }
                    _ => unreachable!(),
                }
            }
            _ => return None,
        };
        memo.insert(key, aff.clone());
        Some(aff)
    }

    let out_aff = eval_post_lockstep(
        graph,
        rates,
        k,
        s,
        &post_roots,
        &post_set,
        &rec_next_map,
        &mut base_invs_work,
        &mut inv_map,
        &mut input_sigs_work,
        &mut consumed_post,
        &mut memo,
    )?;

    // 4. Verify no consumed interior post-node escapes or is read by any unconsumed node of `post_nodes`.
    let root_set: HashSet<SigId> = post_roots.iter().copied().collect();
    for &cid in &consumed_post {
        if !root_set.contains(&cid) && escaping.contains(&cid) {
            return None;
        }
    }
    for &sid in post_nodes {
        if consumed_post.contains(&sid) {
            continue;
        }
        for dep in direct_sig_deps(graph.node(sid)) {
            if consumed_post.contains(&dep) && !root_set.contains(&dep) {
                return None;
            }
            if soa_node_set.contains(&dep) {
                return None;
            }
        }
    }

    lss.base_invariants = base_invs_work;
    lss.input_sigs = input_sigs_work;
    lss.fused_output = Some((
        LinearOutputForm {
            vec_c: out_aff.state,
            coeff_d: out_aff.input,
            bias_y: out_aff.bias,
            uses_next_state: true,
        },
        post_roots,
    ));
    Some(consumed_post)
}

/// Upgrades eligible linear multi-stage `SoaLanes` stages to normalized `LinearStateSpace`
/// (with optional post-stage linear output fusion) in `FastMath` mode.
fn upgrade_soa_linear_state_space(
    graph: &SignalGraph,
    rates: &[Rate],
    stages: &mut Vec<LoopStage>,
) {
    let mut s_idx = 0usize;
    while s_idx < stages.len() {
        let extracted = if let LoopStage::SoaLanes { group, .. } = &stages[s_idx] {
            try_extract_soa_lss(graph, rates, group).map(|(lss, step_affines)| {
                (group.clone(), lss, step_affines)
            })
        } else {
            None
        };

        if let Some((group_clone, mut lss, step_affines)) = extracted {
            if let Some(consumed_post) =
                try_fuse_lss_post_stage(graph, rates, stages, s_idx, &group_clone, &mut lss)
            {
                if let LoopStage::StatelessChunk { nodes } = &mut stages[s_idx + 1] {
                    nodes.retain(|id| !consumed_post.contains(id));
                    if nodes.is_empty() {
                        stages.remove(s_idx + 1);
                    }
                }
            } else {
                // Non-fused LSS: record affine forms for any escaping steps of `stages[s_idx]`.
                let escaping = compute_escaping_nodes(graph, rates, stages);
                let n_steps = group_clone.lane_nodes[0].len();
                for (step, aff) in step_affines.into_iter().enumerate().take(n_steps) {
                    let any_escaping = (0..group_clone.width)
                        .any(|l| escaping.contains(&group_clone.lane_nodes[l][step]));
                    if any_escaping {
                        lss.step_outputs.push((
                            step,
                            LinearOutputForm {
                                vec_c: aff.state,
                                coeff_d: aff.input,
                                bias_y: aff.bias,
                                uses_next_state: false,
                            },
                        ));
                    }
                }
            }
            if let LoopStage::SoaLanes { group, .. } = &mut stages[s_idx] {
                group.linear_ss = Some(Box::new(lss));
            }
        }
        s_idx += 1;
    }
}

/// Identifies profitable single-use sample-rate FMA (`mul_add`) fusions for `FastMath` mode.
fn detect_fmas(
    g: &SignalGraph,
    rates: &[Rate],
    sample_order: &[SigId],
    chunk_schedule: Option<&ChunkSchedule>,
) -> (HashMap<SigId, FmaPlan>, HashSet<SigId>) {
    let mut use_count = vec![0usize; g.nodes.len()];
    for &id in sample_order {
        for dep in direct_sig_deps(g.node(id)) {
            use_count[dep.0] += 1;
        }
    }
    for &out in &g.outputs {
        use_count[out.0] += 1;
    }
    for rg in &g.rec_groups {
        for &n in &rg.next {
            use_count[n.0] += 1;
        }
    }
    if let Some((s, _)) = g.report.latency_samples {
        use_count[s.0] += 1;
    }
    if let Some((TailReportIr::Samples(s), _)) = g.report.tail_samples {
        use_count[s.0] += 1;
    }
    if let Some((s, _)) = g.report.gain_reduction_db {
        use_count[s.0] += 1;
    }
    for tap in &g.taps {
        match &tap.kind {
            TapKind::Meter { signal, .. } | TapKind::DisplayRing { signal, .. } => {
                use_count[signal.0] += 1;
            }
            TapKind::DisplayIndexed { index, signal, .. } => {
                use_count[index.0] += 1;
                use_count[signal.0] += 1;
            }
            TapKind::DisplayFftMagnitude {
                signal, smoothing, ..
            } => {
                use_count[signal.0] += 1;
                use_count[smoothing.0] += 1;
            }
        }
    }

    // Track stage membership & cross-stage scratch nodes so `StatelessChunk`/`RecursiveScc`
    // never fuse across a stage boundary.
    let mut scratch_set: HashSet<SigId> = HashSet::new();
    let mut scalar_stage_of: HashMap<SigId, usize> = HashMap::new();
    if let Some(cs) = chunk_schedule {
        scratch_set.extend(cs.scratch_nodes.iter().copied());
        for (s_idx, stage) in cs.stages.iter().enumerate() {
            if let LoopStage::StatelessChunk { nodes } | LoopStage::RecursiveScc { nodes, .. } =
                stage
            {
                for &sid in nodes {
                    scalar_stage_of.insert(sid, s_idx);
                }
            }
        }
    }

    // Compute 1-sample recurrence-dependence depth so `Add(Mul, Mul)` fuses the true
    // loop-carried recurrence product (ignoring delay-fed `RecPrev` lanes whose `next` is a
    // `Delay`, which have multi-sample latency rather than a 1-sample critical path).
    let mut rec_depth = vec![0usize; g.nodes.len()];
    let mut rec_dep = vec![false; g.nodes.len()];
    for &id in sample_order {
        match g.node(id) {
            SigNode::RecPrev { group, lane } => {
                let next_id = g.rec_groups[group.0].next[*lane];
                if !matches!(g.node(next_id), SigNode::Delay { .. }) {
                    rec_dep[id.0] = true;
                    rec_depth[id.0] = 1;
                }
            }
            SigNode::Unary(_, a) | SigNode::Math1(_, a) => {
                rec_dep[id.0] = rec_dep[a.0];
                rec_depth[id.0] = rec_depth[a.0] + usize::from(rec_dep[a.0]);
            }
            SigNode::Binary(_, a, b) | SigNode::Math2(_, a, b) => {
                let dep = rec_dep[a.0] || rec_dep[b.0];
                rec_dep[id.0] = dep;
                rec_depth[id.0] = rec_depth[a.0].max(rec_depth[b.0]) + usize::from(dep);
            }
            SigNode::Select {
                cond,
                when_true,
                when_false,
            } => {
                let dep = rec_dep[cond.0] || rec_dep[when_true.0] || rec_dep[when_false.0];
                rec_dep[id.0] = dep;
                rec_depth[id.0] = rec_depth[cond.0]
                    .max(rec_depth[when_true.0])
                    .max(rec_depth[when_false.0])
                    + usize::from(dep);
            }
            _ => {}
        }
    }

    let mut fma_plans: HashMap<SigId, FmaPlan> = HashMap::new();
    let mut consumed_muls: HashSet<SigId> = HashSet::new();

    for &id in sample_order {
        if rates[id.0] != Rate::Sample {
            continue;
        }
        let id_stage = scalar_stage_of.get(&id).copied();
        let is_fusable_mul = |mid: SigId| -> Option<(SigId, SigId)> {
            if rates[mid.0] == Rate::Sample
                && use_count[mid.0] == 1
                && !consumed_muls.contains(&mid)
                && !scratch_set.contains(&mid)
            {
                let mid_stage = scalar_stage_of.get(&mid).copied();
                if (id_stage.is_some() || mid_stage.is_some()) && id_stage != mid_stage {
                    return None;
                }
                if let SigNode::Binary(BinaryOp::Mul, a, b) = g.node(mid) {
                    return Some((*a, *b));
                }
            }
            None
        };
        match g.node(id) {
            SigNode::Binary(BinaryOp::Add, x, y) => {
                let fx = is_fusable_mul(*x);
                let fy = is_fusable_mul(*y);
                let pick_y = match (fx, fy) {
                    (Some(_), Some(_)) => rec_depth[y.0] > rec_depth[x.0],
                    (None, Some(_)) => true,
                    _ => false,
                };
                if pick_y {
                    let (a, b) = fy.unwrap();
                    consumed_muls.insert(*y);
                    fma_plans.insert(
                        id,
                        FmaPlan {
                            a,
                            b,
                            c: *x,
                            neg_a: false,
                            neg_c: false,
                        },
                    );
                } else if let Some((a, b)) = fx {
                    consumed_muls.insert(*x);
                    fma_plans.insert(
                        id,
                        FmaPlan {
                            a,
                            b,
                            c: *y,
                            neg_a: false,
                            neg_c: false,
                        },
                    );
                }
            }
            SigNode::Binary(BinaryOp::Sub, x, y) => {
                if let Some((a, b)) = is_fusable_mul(*x) {
                    consumed_muls.insert(*x);
                    fma_plans.insert(
                        id,
                        FmaPlan {
                            a,
                            b,
                            c: *y,
                            neg_a: false,
                            neg_c: true,
                        },
                    );
                } else if let Some((a, b)) = is_fusable_mul(*y) {
                    consumed_muls.insert(*y);
                    fma_plans.insert(
                        id,
                        FmaPlan {
                            a,
                            b,
                            c: *x,
                            neg_a: true,
                            neg_c: false,
                        },
                    );
                }
            }
            _ => {}
        }
    }

    (fma_plans, consumed_muls)
}

/// Iterative Tarjan's SCC returning components in topological order (edges point producer -> consumer).
fn tarjan_scc(n: usize, adj: &[Vec<usize>]) -> Vec<Vec<usize>> {
    const UNVISITED: usize = usize::MAX;
    let mut index = 0usize;
    let mut indices = vec![UNVISITED; n];
    let mut lowlink = vec![0usize; n];
    let mut on_stack = vec![false; n];
    let mut tarjan_stack: Vec<usize> = Vec::new();
    let mut sccs: Vec<Vec<usize>> = Vec::new();
    let mut frames: Vec<(usize, usize)> = Vec::new();

    for root in 0..n {
        if indices[root] != UNVISITED {
            continue;
        }
        indices[root] = index;
        lowlink[root] = index;
        index += 1;
        tarjan_stack.push(root);
        on_stack[root] = true;
        frames.push((root, 0));

        while let Some((v, next_edge)) = frames.last_mut() {
            let v = *v;
            if *next_edge < adj[v].len() {
                let w = adj[v][*next_edge];
                *next_edge += 1;
                if indices[w] == UNVISITED {
                    indices[w] = index;
                    lowlink[w] = index;
                    index += 1;
                    tarjan_stack.push(w);
                    on_stack[w] = true;
                    frames.push((w, 0));
                } else if on_stack[w] {
                    lowlink[v] = lowlink[v].min(indices[w]);
                }
            } else {
                frames.pop();
                if let Some(&(parent, _)) = frames.last() {
                    lowlink[parent] = lowlink[parent].min(lowlink[v]);
                }
                if lowlink[v] == indices[v] {
                    let mut comp = Vec::new();
                    while let Some(w) = tarjan_stack.pop() {
                        on_stack[w] = false;
                        comp.push(w);
                        if w == v {
                            break;
                        }
                    }
                    sccs.push(comp);
                }
            }
        }
    }
    sccs.reverse();
    sccs
}

#[allow(clippy::too_many_arguments)]
fn build_summary(
    graph: &SignalGraph,
    rates: &[Rate],
    block_deps: &[BlockDeps],
    delay_plans: &[DelayPlan],
    chunk_schedule: Option<&ChunkSchedule>,
    lookahead_bq: Option<&super::lookahead_bq::LookaheadBqPlan>,
    persistent_state_bytes: usize,
    jsfx_mem_slots: u64,
    chunk_size: usize,
) -> FunctionalDspSummary {
    let mut tier = RateTierCounts::default();
    for (i, &r) in rates.iter().enumerate() {
        match r {
            Rate::Const => tier.constant += 1,
            Rate::Init => tier.init += 1,
            Rate::Block => {
                let d = block_deps[i];
                match (d.slider, d.transport) {
                    (true, true) => tier.block_mixed += 1,
                    (true, false) => tier.block_slider += 1,
                    (false, true) => tier.block_transport += 1,
                    (false, false) => tier.init += 1,
                }
            }
            Rate::Sample => tier.sample += 1,
        }
    }

    let delay_lines = delay_plans
        .iter()
        .map(|dp| DelayLineSummary {
            max_delay: dp.max_delay,
            storage: match dp.storage {
                DelayStorage::Zero => "zero",
                DelayStorage::Scalar1 => "scalar1",
                DelayStorage::Scalar2 => "scalar2",
                DelayStorage::ShiftArray(_) => "shift_array",
                DelayStorage::RingBuffer { .. } => "ring_buffer",
            },
            saturation_elided: dp.elide_saturation,
            shared_with_feedback: dp.shared_rec.is_some(),
        })
        .collect();

    let (
        stack_scratch_bytes,
        preallocated_scratch_bytes,
        loop_split_count,
        stateless_loop_count,
        recursive_loop_count,
        soa_lane_groups,
    ) = if let Some(cs) = chunk_schedule {
        let mut stateless = 0;
        let mut recursive = 0;
        for st in &cs.stages {
            match st {
                LoopStage::StatelessChunk { .. } => stateless += 1,
                LoopStage::RecursiveScc { .. }
                | LoopStage::SoaLanes { .. }
                | LoopStage::Lookahead1p { .. }
                | LoopStage::LookaheadBq { .. } => recursive += 1,
                LoopStage::Taps { .. } => {}
            }
        }
        (
            cs.stack_scratch_bytes,
            cs.heap_scratch_bytes,
            stateless + recursive,
            stateless,
            recursive,
            cs.soa_groups.iter().map(|g| g.width).collect(),
        )
    } else {
        (0, 0, 1, 0, 1, Vec::new())
    };

    let lookahead_biquads = if let Some(lbq) = lookahead_bq {
        lbq.channels.len()
    } else if let Some(cs) = chunk_schedule {
        cs.stages
            .iter()
            .map(|st| match st {
                LoopStage::LookaheadBq { channels } => channels.len(),
                _ => 0,
            })
            .sum()
    } else {
        0
    };

    FunctionalDspSummary {
        compliant: true,
        num_inputs: graph
            .nodes
            .iter()
            .filter_map(|n| match n {
                SigNode::Input(c) => Some(*c + 1),
                _ => None,
            })
            .max()
            .unwrap_or(0),
        num_outputs: graph.outputs.len(),
        rates: tier,
        delay_lines,
        rdtable_count: graph.tables.len(),
        feedback_groups: graph.rec_groups.len(),
        memory: MemoryFootprintSummary {
            persistent_state_bytes,
            stack_scratch_bytes,
            preallocated_scratch_bytes,
            jsfx_mem_slots,
        },
        chunk_size,
        loop_split_count,
        stateless_loop_count,
        recursive_loop_count,
        soa_lane_groups,
        lookahead_biquads,
    }
}
