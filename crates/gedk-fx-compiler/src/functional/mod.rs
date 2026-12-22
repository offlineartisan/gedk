//! Functional DSP subset (`SignalBus<N>`) and Signal Graph IR optimization pipeline.
//!
//! Coexists alongside imperative gedk: effects exporting `dsp` lower directly into a pure
//! Signal Graph IR before imperative validation, pass through normalization/CSE, multi-rate
//! hoisting, interval-proven delay planning, temporal-dependency chunked loop splitting (`-vec`),
//! and parallel-lane SoA packing, and emit both `--target rust` (`pub struct Dsp`) and
//! `--target jsfx`.

pub mod emit_jsfx;
pub mod emit_rust;
pub mod eval;
pub mod faithful_math;
pub mod interp;
pub mod interval_fixpoint;
pub mod lookahead_1p;
pub mod lookahead_bq;
pub mod midi;
pub mod midi_codegen;
pub mod opt;

use std::collections::{HashMap, HashSet};

use crate::ir::{BufferId, GlobalId, Loc};

/// Compilation mode for functional Native DSP generation (developer/test seam).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum FunctionalOptMode {
    /// Direct scalar evaluation of the raw unhashed, unnormalized, unhoisted signal tree.
    Unoptimized,
    /// Normalized + CSE + rate-hoisted single scalar loop.
    NormalizedScalar,
    /// Full pipeline: normalized + CSE + hoisted + chunked `-vec` loop splitting + SoA lanes.
    /// Strictly 0-ULP bit-identical to `Unoptimized` and `GraphInterpreter`.
    #[default]
    Optimized,
    /// Opt-in error-bounded high-speed mode: enables FMA (`mul_add`) fusion, automatic
    /// Lookahead-4 Hillis-Steele 1-pole IIR prefix-scan, automatic Lookahead-4 Block-State-Space
    /// 2-state biquad/SVF lowering, Linear State-Space SVF/biquad normalization for `SoaLanes`,
    /// and branchless faithful `sin`/`cos` lowering (matches `Optimized` within `<= 1e-12`).
    FastMath,
}

/// Default chunk size for `-vec` loop splitting.
pub const DEFAULT_CHUNK_SIZE: usize = 32;

/// Hard cap on per-call stack scratch bytes before spilling to preallocated heap scratch.
pub const STACK_SCRATCH_CAP_BYTES: usize = 16 * 1024;

/// Maximum channel count supported by `SignalBus<N>` (matches JSFX 64-channel `spl` ceiling).
pub const MAX_BUS_CHANNELS: usize = gedk_fx_spec::limits::MAX_SIGNAL_BUS_CHANNELS;

/// Maximum polyphonic voice pool size supported by functional MIDI primitives.
pub const MAX_POLY_VOICES: usize = gedk_fx_spec::limits::MAX_MIDI_VOICES;

/// Per-voice MIDI signal field.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum VoiceMidiField {
    Gate,
    Note,
    Freq,
    Velocity,
    Trigger,
}

/// Sample-accurate functional MIDI signal primitive.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum MidiSignal {
    MonoGate,
    MonoNote,
    MonoFreq,
    MonoVelocity,
    MonoTrigger,
    Bend,
    Aftertouch,
    Cc(u8),
    Voice {
        voice: u8,
        field: VoiceMidiField,
    },
}

impl MidiSignal {
    /// Exact finite value interval guaranteed by the compiler-managed MIDI state machine.
    pub fn interval(self) -> Interval {
        match self {
            Self::MonoGate
            | Self::MonoVelocity
            | Self::MonoTrigger
            | Self::Aftertouch
            | Self::Cc(_)
            | Self::Voice {
                field: VoiceMidiField::Gate | VoiceMidiField::Velocity | VoiceMidiField::Trigger,
                ..
            } => Interval::bounded_finite(0.0, 1.0, false),
            Self::Bend => Interval::bounded_finite(-1.0, 1.0, false),
            Self::MonoNote
            | Self::Voice {
                field: VoiceMidiField::Note,
                ..
            } => Interval::bounded_finite(0.0, 127.0, false),
            Self::MonoFreq
            | Self::Voice {
                field: VoiceMidiField::Freq,
                ..
            } => Interval::bounded_finite(8.175_798_915_643_707, 12_543.853_951_415_975, false),
        }
    }
}

/// Summary of surviving functional MIDI signals in a compiled graph.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct MidiUsage {
    pub uses_mono: bool,
    pub uses_bend: bool,
    pub uses_aftertouch: bool,
    pub used_ccs: Vec<u8>,
    pub poly_voice_count: usize,
    pub distinct_signals: Vec<MidiSignal>,
}

impl MidiUsage {
    pub fn is_empty(&self) -> bool {
        self.distinct_signals.is_empty()
    }

    pub fn uses_notes(&self) -> bool {
        self.uses_mono || self.poly_voice_count > 0
    }

    pub fn cc_slot(&self, cc: u8) -> Option<usize> {
        self.used_ccs.binary_search(&cc).ok()
    }

    pub fn signal_slot(&self, sig: MidiSignal) -> Option<usize> {
        self.distinct_signals.binary_search(&sig).ok()
    }

    /// Fixed JSFX memory slots required for compiler-managed functional MIDI state.
    pub fn jsfx_mem_slots(&self) -> u64 {
        if self.is_empty() {
            return 0;
        }
        // 256-slot event queue: 4 fields (offset, status, d1, d2) = 1024 slots
        // + 128-slot overflow release mask = 128 slots
        let mut slots: u64 = 4 * 256 + 128;
        if self.uses_mono {
            // 128-slot mono note stack (pitch, vel)
            slots += 2 * 128;
        }
        if self.poly_voice_count > 0 {
            // 6 arrays (gate, note, freq, vel, trig, age) + 1 rank scratch array for age compaction
            slots += 7 * (self.poly_voice_count as u64);
        }
        if !self.used_ccs.is_empty() {
            // 3 arrays (cc value, overflow_cc_has, overflow_cc_val)
            slots += 3 * (self.used_ccs.len() as u64);
        }
        slots
    }

    /// Persistent Rust state footprint in bytes for functional MIDI state.
    pub fn persistent_state_bytes(&self) -> usize {
        if self.is_empty() {
            return 0;
        }
        // Queue (256 * (4 + 3) ~= 1792) + overflow mask + cursors
        let mut bytes: usize = 256 * 8 + 64;
        if self.uses_mono {
            bytes += 128 * 2 + 5 * 8;
        }
        if self.uses_bend {
            bytes += 8;
        }
        if self.uses_aftertouch {
            bytes += 8;
        }
        if self.poly_voice_count > 0 {
            bytes += self.poly_voice_count * 6 * 8 + 8;
        }
        if !self.used_ccs.is_empty() {
            bytes += self.used_ccs.len() * (8 + 1 + 8);
        }
        bytes
    }
}

/// Node identifier in a [`SignalGraph`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct SigId(pub usize);

/// Recursive feedback group identifier in a [`SignalGraph`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct RecGroupId(pub usize);

/// Multi-rate tier ordered from slowest to fastest (`Const < Init < Block < Sample`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Rate {
    Const,
    Init,
    Block,
    Sample,
}

/// Block-rate dependency flags tracked separately so mixed slider+transport nodes refresh
/// whenever either changes (including during active parameter ramps).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Hash)]
pub struct BlockDeps {
    pub slider: bool,
    pub transport: bool,
}

impl BlockDeps {
    pub const NONE: Self = Self {
        slider: false,
        transport: false,
    };
    pub const SLIDER: Self = Self {
        slider: true,
        transport: false,
    };
    pub const TRANSPORT: Self = Self {
        slider: false,
        transport: true,
    };

    pub const fn union(self, other: Self) -> Self {
        Self {
            slider: self.slider || other.slider,
            transport: self.transport || other.transport,
        }
    }
}

/// Conservative value interval tracked for delay bounds and saturation elision.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Interval {
    pub min: f64,
    pub max: f64,
    pub may_be_non_finite: bool,
    /// True if this value depends (even indirectly) on an unvalidated external slider/param input
    /// without a subsequent constant-bounded clamp that eliminates non-finite / out-of-range values.
    pub raw_param_dependent: bool,
}

impl Interval {
    pub fn constant(v: f64) -> Self {
        if v.is_finite() {
            Self {
                min: v,
                max: v,
                may_be_non_finite: false,
                raw_param_dependent: false,
            }
        } else {
            Self {
                min: f64::NEG_INFINITY,
                max: f64::INFINITY,
                may_be_non_finite: true,
                raw_param_dependent: false,
            }
        }
    }

    pub fn unbounded(raw_param_dependent: bool) -> Self {
        Self {
            min: f64::NEG_INFINITY,
            max: f64::INFINITY,
            may_be_non_finite: true,
            raw_param_dependent,
        }
    }

    pub fn bounded_finite(min: f64, max: f64, raw_param_dependent: bool) -> Self {
        if min.is_finite() && max.is_finite() && min <= max {
            Self {
                min,
                max,
                may_be_non_finite: false,
                raw_param_dependent,
            }
        } else {
            Self::unbounded(raw_param_dependent)
        }
    }

    pub fn is_finite_bounded(&self) -> bool {
        !self.may_be_non_finite && self.min.is_finite() && self.max.is_finite() && self.min <= self.max
    }

    /// True when the truncated f64 value is guaranteed in `[0.0, upper as f64]` even under
    /// arbitrary raw `set_param` values (including `NaN`, `±Inf`, `1e30`).
    pub fn proven_in_index_range_for_elision(&self, upper: usize) -> bool {
        self.is_finite_bounded()
            && !self.raw_param_dependent
            && self.min >= 0.0
            && self.max.trunc() <= upper as f64
            && self.max < (upper as f64) + 1.0
    }
}

/// Host/transport variables readable inside functional `dsp`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum HostVar {
    Srate,
    SamplesBlock,
    NumCh,
    Tempo,
    PlayState,
    PlayPosition,
    BeatPosition,
    TsNum,
    TsDenom,
}

impl HostVar {
    pub fn from_name(name: &str) -> Option<Self> {
        match name {
            "srate" => Some(Self::Srate),
            "samplesblock" => Some(Self::SamplesBlock),
            "num_ch" => Some(Self::NumCh),
            "tempo" => Some(Self::Tempo),
            "play_state" => Some(Self::PlayState),
            "play_position" => Some(Self::PlayPosition),
            "beat_position" => Some(Self::BeatPosition),
            "ts_num" => Some(Self::TsNum),
            "ts_denom" => Some(Self::TsDenom),
            _ => None,
        }
    }

    pub fn rate(self) -> Rate {
        match self {
            Self::Srate | Self::NumCh => Rate::Init,
            Self::SamplesBlock
            | Self::Tempo
            | Self::PlayState
            | Self::PlayPosition
            | Self::BeatPosition
            | Self::TsNum
            | Self::TsDenom => Rate::Block,
        }
    }

    pub fn block_deps(self) -> BlockDeps {
        match self.rate() {
            Rate::Block => BlockDeps::TRANSPORT,
            _ => BlockDeps::NONE,
        }
    }

    pub fn rust_field(self) -> &'static str {
        match self {
            Self::Srate => "self.srate",
            Self::SamplesBlock => "self.samplesblock",
            Self::NumCh => "self.num_ch",
            Self::Tempo => "self.tempo",
            Self::PlayState => "self.play_state",
            Self::PlayPosition => "self.play_position",
            Self::BeatPosition => "self.beat_position",
            Self::TsNum => "self.ts_num",
            Self::TsDenom => "self.ts_denom",
        }
    }

    pub fn jsfx_name(self) -> &'static str {
        match self {
            Self::Srate => "srate",
            Self::SamplesBlock => "samplesblock",
            Self::NumCh => "num_ch",
            Self::Tempo => "tempo",
            Self::PlayState => "play_state",
            Self::PlayPosition => "play_position",
            Self::BeatPosition => "beat_position",
            Self::TsNum => "ts_num",
            Self::TsDenom => "ts_denom",
        }
    }
}

/// Pure unary operators admitted in functional DSP.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum UnaryOp {
    Neg,
    Not,
    BitNot,
}

/// Pure binary operators admitted in functional DSP.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum BinaryOp {
    Add,
    Sub,
    Mul,
    Div,
    Mod,
    Pow,
    Eq,
    Ne,
    Lt,
    Le,
    Gt,
    Ge,
    BitAnd,
    BitOr,
    BitXor,
    Shl,
    Shr,
}

/// Closed allowlist of unary pure math builtins.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum MathFn1 {
    Sin,
    Cos,
    Tan,
    Asin,
    Acos,
    Atan,
    Sqrt,
    Exp,
    Log,
    Log10,
    Log2,
    Abs,
    Sign,
    Floor,
    Ceil,
    Round,
    Trunc,
    InvSqrt,
    Sqr,
}

impl MathFn1 {
    pub fn from_name(name: &str) -> Option<Self> {
        match name {
            "sin" => Some(Self::Sin),
            "cos" => Some(Self::Cos),
            "tan" => Some(Self::Tan),
            "asin" => Some(Self::Asin),
            "acos" => Some(Self::Acos),
            "atan" => Some(Self::Atan),
            "sqrt" => Some(Self::Sqrt),
            "exp" => Some(Self::Exp),
            "log" => Some(Self::Log),
            "log10" => Some(Self::Log10),
            "log2" => Some(Self::Log2),
            "abs" => Some(Self::Abs),
            "sign" => Some(Self::Sign),
            "floor" => Some(Self::Floor),
            "ceil" => Some(Self::Ceil),
            "round" => Some(Self::Round),
            "trunc" => Some(Self::Trunc),
            "invsqrt" => Some(Self::InvSqrt),
            "sqr" => Some(Self::Sqr),
            _ => None,
        }
    }
}

/// Closed allowlist of binary pure math builtins.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum MathFn2 {
    Atan2,
    Pow,
    Min,
    Max,
}

impl MathFn2 {
    pub fn from_name(name: &str) -> Option<Self> {
        match name {
            "atan2" => Some(Self::Atan2),
            "pow" => Some(Self::Pow),
            "min" => Some(Self::Min),
            "max" => Some(Self::Max),
            _ => None,
        }
    }
}

/// A single node in the Signal Graph IR.
#[derive(Debug, Clone)]
pub enum SigNode {
    /// Numeric literal.
    Const(f64),
    /// Audio input channel `0..num_inputs`.
    Input(usize),
    /// Slider parameter index into `program.sliders`.
    Slider(usize),
    /// Host or transport variable.
    Host(HostVar),
    /// Sample-accurate functional MIDI signal.
    Midi(MidiSignal),
    /// Unary pure operation.
    Unary(UnaryOp, SigId),
    /// Binary pure operation.
    Binary(BinaryOp, SigId, SigId),
    /// Unary pure math function.
    Math1(MathFn1, SigId),
    /// Binary pure math function.
    Math2(MathFn2, SigId, SigId),
    /// Strict branchless selection: evaluates both `when_true` and `when_false`.
    Select {
        cond: SigId,
        when_true: SigId,
        when_false: SigId,
    },
    /// Bounded delay line (`z1` is `Delay` with `delay = Const(1.0), max_samples = Some(1)`).
    Delay {
        input: SigId,
        delay: SigId,
        max_samples: Option<usize>,
        /// When true, `delay` is an already-converted/saturated non-negative integer offset
        /// produced by time-invariant delay merging (sums individually saturated integer offsets).
        pre_saturated: bool,
        loc: Loc,
    },
    /// Previous-sample output of lane `lane` of recursive group `group` (`+0.0` at `t = 0`).
    RecPrev {
        group: RecGroupId,
        lane: usize,
    },
    /// Read-only lookup table index parameter (`0..size-1`), valid only inside `RdTableDef::init_expr`.
    TableIndex(usize),
    /// Read-only lookup table access at runtime `index`.
    RdTable {
        table: usize,
        index: SigId,
        loc: Loc,
    },
    /// Bounds-checked frame-indexed lookup into a compile-time `AudioAsset`.
    AudioTable {
        asset: usize,
        frame: SigId,
        channel: SigId,
        loc: Loc,
    },
}

/// Supported periodic analysis windows for `fftMagnitude`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum FftWindow {
    Hann,
    Hamming,
    Blackman,
    Rect,
}

impl FftWindow {
    pub fn from_name(name: &str) -> Option<Self> {
        match name {
            "hann" => Some(Self::Hann),
            "hamming" => Some(Self::Hamming),
            "blackman" => Some(Self::Blackman),
            "rect" => Some(Self::Rect),
            _ => None,
        }
    }

    /// Exact periodic window coefficient at `n` for length `size` (`0 <= n < size`).
    pub fn coeff(self, n: usize, size: usize) -> f64 {
        let phase = 2.0_f64 * std::f64::consts::PI * (n as f64) / (size as f64);
        match self {
            Self::Rect => 1.0_f64,
            Self::Hann => 0.5_f64 - 0.5_f64 * phase.cos(),
            Self::Hamming => 0.54_f64 - 0.46_f64 * phase.cos(),
            Self::Blackman => {
                0.42_f64 - 0.5_f64 * phase.cos() + 0.08_f64 * (2.0_f64 * phase).cos()
            }
        }
    }

    /// Exact sum of periodic window coefficients `sum_{n=0}^{size-1} w[n]`.
    pub fn sum(self, size: usize) -> f64 {
        let mut s = 0.0_f64;
        for n in 0..size {
            s += self.coeff(n, size);
        }
        s
    }
}

/// Simultaneous causal feedback group.
#[derive(Debug, Clone)]
pub struct RecGroup {
    pub id: RecGroupId,
    pub width: usize,
    /// Next-sample expressions for each lane `0..width`.
    pub next: Vec<SigId>,
    pub loc: Loc,
}

/// Read-only lookup table filled at compile or init time.
#[derive(Debug, Clone)]
pub struct RdTableDef {
    pub size: usize,
    /// Pure expression over `TableIndex(table_id)`, constants, configs, and `srate`.
    pub init_expr: SigId,
    pub loc: Loc,
}

/// Ordered panel tap sink root (never DCE'd or merged).
#[derive(Debug, Clone)]
pub enum TapKind {
    Meter {
        meter_decl_idx: usize,
        global_id: GlobalId,
        signal: SigId,
    },
    DisplayRing {
        display_decl_idx: usize,
        buffer_id: BufferId,
        length: u64,
        signal: SigId,
    },
    DisplayIndexed {
        display_decl_idx: usize,
        buffer_id: BufferId,
        length: u64,
        index: SigId,
        signal: SigId,
    },
    DisplayFftMagnitude {
        display_decl_idx: usize,
        buffer_id: BufferId,
        size: usize,
        hop: usize,
        window: FftWindow,
        signal: SigId,
        smoothing: SigId,
        db: bool,
        floor: f64,
    },
}

#[derive(Debug, Clone)]
pub struct TapSink {
    pub kind: TapKind,
    pub loc: Loc,
}

/// Activation-fixed tail reporting mode for `report.tailSamples`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TailReportIr {
    /// `"none"` (`0` for CLAP/VST3/Device; JSFX `ext_tail_size = -2` only when strictly stateless
    /// and statically proven to produce silence from silence, else `0`).
    None,
    /// `"infinite"` (`u32::MAX` for CLAP/VST3/Device; JSFX `ext_tail_size = -1`).
    Infinite,
    /// Activation-fixed `Const`/`Init`-rate sample count expression.
    Samples(SigId),
}

/// Declarative DSP-to-host report metadata (`return { output, signals?, report? }`).
#[derive(Debug, Clone, Default)]
pub struct HostReportIr {
    pub latency_samples: Option<(SigId, Loc)>,
    pub tail_samples: Option<(TailReportIr, Loc)>,
    pub gain_reduction_db: Option<(SigId, Loc)>,
}

/// Flat Signal Graph IR representation.
#[derive(Debug, Clone, Default)]
pub struct SignalGraph {
    pub nodes: Vec<SigNode>,
    pub rec_groups: Vec<RecGroup>,
    pub tables: Vec<RdTableDef>,
    pub outputs: Vec<SigId>,
    pub taps: Vec<TapSink>,
    /// Declarative DSP-to-host report metadata (`report: { latencySamples?, tailSamples?, gainReductionDb? }`).
    pub report: HostReportIr,
    /// Explicit polyphonic voice allocator pool size (`1..=MAX_POLY_VOICES`), preserved
    /// independently of individual voice read liveness whenever any `Voice` node survives.
    pub poly_voice_count: Option<usize>,
}

impl SignalGraph {
    pub fn push(&mut self, node: SigNode) -> SigId {
        let id = SigId(self.nodes.len());
        self.nodes.push(node);
        id
    }

    pub fn node(&self, id: SigId) -> &SigNode {
        &self.nodes[id.0]
    }
}

/// Functional DSP attachment on `ir::Program`.
#[derive(Debug, Clone)]
pub struct FunctionalProgram {
    pub num_inputs: usize,
    pub num_outputs: usize,
    pub dsp_loc: Loc,
    /// `(module_idx, span_start, span_end)` for LSP hover / outline.
    pub dsp_span: (usize, u32, u32),
    /// Raw unhashed, unnormalized, unhoisted signal graph (used directly by `Unoptimized` mode).
    pub raw: SignalGraph,
    /// Pre-validated default optimized graph summary for `Analysis` / LSP / JSFX limit checking.
    pub compiled_default: Option<CompiledGraph>,
}

/// Compiler-chosen delay line backing storage strategy.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DelayStorage {
    /// Zero delay: direct wire, zero storage.
    Zero,
    /// `max_delay == 1`: single scalar field.
    Scalar1,
    /// `max_delay == 2`: two scalar fields.
    Scalar2,
    /// `3 <= max_delay <= SHIFT_ARRAY_MAX`: inline fixed shift array `[f64; max_delay]`.
    ShiftArray(usize),
    /// Power-of-two ring buffer with shared `iota` bitmask indexing.
    RingBuffer { cap: usize, mask: usize },
}

/// Storage & bounds plan for one `SigNode::Delay` node.
#[derive(Debug, Clone)]
pub struct DelayPlan {
    pub node: SigId,
    pub max_delay: usize,
    pub storage: DelayStorage,
    /// True if runtime `[0.0, max_delay as f64]` saturation can be elided safely even under raw `set_param`.
    pub elide_saturation: bool,
    /// If the delayed input is `RecPrev(group, lane)` and this delay is static-1, share the rec state slot.
    pub shared_rec: Option<(RecGroupId, usize)>,
    /// Extra ring capacity slots allocated to prevent chunk-write overwrite hazards across chunk loops.
    pub ring_slack: usize,
}

/// Bounds & elision plan for one `rdtable`.
#[derive(Debug, Clone)]
pub struct RdTablePlan {
    pub table: usize,
    pub size: usize,
    /// Per `RdTable` node id: whether runtime index saturation is elided.
    pub node_elide_saturation: Vec<(SigId, bool)>,
    /// True if the table depends only on `TableIndex` and `Const` (can be precomputed or filled in `init`).
    pub init_rate: Rate,
}

/// Bounds plan for one tap sink.
#[derive(Debug, Clone)]
pub struct TapPlan {
    pub tap_index: usize,
    pub elide_bounds_check: bool,
}

/// Single-use FMA (`mul_add`) fusion plan for `FunctionalOptMode::FastMath`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FmaPlan {
    pub a: SigId,
    pub b: SigId,
    pub c: SigId,
    pub neg_a: bool,
    pub neg_c: bool,
}

/// Block-rate vector coefficient expression for a normalized `LinearStateSpace` `SoaLanes` bank.
#[derive(Debug, Clone, PartialEq)]
pub enum VecCoeffExpr {
    Zero,
    Const(f64),
    /// Index into `LinearStateSpace::base_invariants` (`[f64; K]` hoisted once per block).
    Inv(usize),
    Neg(Box<VecCoeffExpr>),
    Add(Box<VecCoeffExpr>, Box<VecCoeffExpr>),
    Sub(Box<VecCoeffExpr>, Box<VecCoeffExpr>),
    Mul(Box<VecCoeffExpr>, Box<VecCoeffExpr>),
}

impl VecCoeffExpr {
    pub fn is_zero(&self) -> bool {
        matches!(self, Self::Zero) || matches!(self, Self::Const(v) if *v == 0.0)
    }

    pub fn is_one(&self) -> bool {
        matches!(self, Self::Const(v) if *v == 1.0)
    }

    pub fn is_neg_one(&self) -> bool {
        matches!(self, Self::Const(v) if *v == -1.0)
    }

    pub fn simplify(self) -> Self {
        match self {
            Self::Const(0.0) => Self::Zero,
            Self::Neg(a) => match a.simplify() {
                Self::Zero => Self::Zero,
                Self::Const(v) => Self::Const(-v),
                Self::Neg(x) => *x,
                Self::Sub(x, y) => Self::Sub(y, x).simplify(),
                other => Self::Neg(Box::new(other)),
            },
            Self::Add(a, b) => {
                let a = a.simplify();
                let b = b.simplify();
                if a.is_zero() {
                    return b;
                }
                if b.is_zero() {
                    return a;
                }
                match (a, b) {
                    (Self::Const(x), Self::Const(y)) => Self::Const(x + y).simplify(),
                    (x, Self::Neg(y)) => Self::Sub(Box::new(x), y).simplify(),
                    (Self::Neg(x), y) => Self::Sub(Box::new(y), x).simplify(),
                    (Self::Sub(c, x), Self::Const(y)) => {
                        if let Self::Const(cv) = *c {
                            Self::Sub(Box::new(Self::Const(cv + y)), x).simplify()
                        } else {
                            Self::Add(Box::new(Self::Sub(c, x)), Box::new(Self::Const(y)))
                        }
                    }
                    (x, y) => Self::Add(Box::new(x), Box::new(y)),
                }
            }
            Self::Sub(a, b) => {
                let a = a.simplify();
                let b = b.simplify();
                if b.is_zero() {
                    return a;
                }
                if a.is_zero() {
                    return Self::Neg(Box::new(b)).simplify();
                }
                if a == b {
                    return Self::Zero;
                }
                match (a, b) {
                    (Self::Const(x), Self::Const(y)) => Self::Const(x - y).simplify(),
                    (x, Self::Neg(y)) => Self::Add(Box::new(x), y).simplify(),
                    // `(2 - 2*a3) - 1 => 1 - 2*a3`
                    (Self::Sub(c, x), Self::Const(y)) => {
                        if let Self::Const(cv) = *c {
                            Self::Sub(Box::new(Self::Const(cv - y)), x).simplify()
                        } else {
                            Self::Sub(Box::new(Self::Sub(c, x)), Box::new(Self::Const(y)))
                        }
                    }
                    // `(2 + x) - 1 => 1 + x`
                    (Self::Add(c, x), Self::Const(y)) => {
                        if let Self::Const(cv) = *c {
                            Self::Add(Box::new(Self::Const(cv - y)), x).simplify()
                        } else {
                            Self::Sub(Box::new(Self::Add(c, x)), Box::new(Self::Const(y)))
                        }
                    }
                    (x, y) => Self::Sub(Box::new(x), Box::new(y)),
                }
            }
            Self::Mul(a, b) => {
                let a = a.simplify();
                let b = b.simplify();
                if a.is_zero() || b.is_zero() {
                    return Self::Zero;
                }
                if a.is_one() {
                    return b;
                }
                if b.is_one() {
                    return a;
                }
                if a.is_neg_one() {
                    return Self::Neg(Box::new(b)).simplify();
                }
                if b.is_neg_one() {
                    return Self::Neg(Box::new(a)).simplify();
                }
                match (a, b) {
                    (Self::Const(x), Self::Const(y)) => Self::Const(x * y).simplify(),
                    (Self::Neg(x), y) => {
                        Self::Neg(Box::new(Self::Mul(x, Box::new(y)).simplify())).simplify()
                    }
                    (x, Self::Neg(y)) => {
                        Self::Neg(Box::new(Self::Mul(Box::new(x), y).simplify())).simplify()
                    }
                    // Distribute scalar constant over `Add`/`Sub` so `2 * (1 - a3) - 1` folds to `1 - 2*a3`.
                    (Self::Const(k), Self::Sub(x, y)) | (Self::Sub(x, y), Self::Const(k)) => {
                        let lx = Self::Mul(Box::new(Self::Const(k)), x).simplify();
                        let ly = Self::Mul(Box::new(Self::Const(k)), y).simplify();
                        Self::Sub(Box::new(lx), Box::new(ly)).simplify()
                    }
                    (Self::Const(k), Self::Add(x, y)) | (Self::Add(x, y), Self::Const(k)) => {
                        let lx = Self::Mul(Box::new(Self::Const(k)), x).simplify();
                        let ly = Self::Mul(Box::new(Self::Const(k)), y).simplify();
                        Self::Add(Box::new(lx), Box::new(ly)).simplify()
                    }
                    // Canonicalize `Const` on the left so CSE matches `2*a2` identically.
                    (x, Self::Const(k)) => Self::Mul(Box::new(Self::Const(k)), Box::new(x)),
                    (x, y) => Self::Mul(Box::new(x), Box::new(y)),
                }
            }
            other => other,
        }
    }

    pub fn negate(self) -> Self {
        Self::Neg(Box::new(self)).simplify()
    }

    pub fn add_expr(self, rhs: Self) -> Self {
        Self::Add(Box::new(self), Box::new(rhs)).simplify()
    }

    pub fn sub_expr(self, rhs: Self) -> Self {
        Self::Sub(Box::new(self), Box::new(rhs)).simplify()
    }

    pub fn mul_expr(self, rhs: Self) -> Self {
        Self::Mul(Box::new(self), Box::new(rhs)).simplify()
    }
}

/// One affine output combination `sum_j vec_c[j] * state[j] + coeff_d * x + bias_y`.
#[derive(Debug, Clone)]
pub struct LinearOutputForm {
    pub vec_c: Vec<VecCoeffExpr>,
    pub coeff_d: VecCoeffExpr,
    pub bias_y: VecCoeffExpr,
    /// True when `vec_c` multiplies updated states `s[t]`; false for pre-update `s[t-1]`.
    pub uses_next_state: bool,
}

/// Normalized linear state-space form (`FastMath` mode) for a multi-stage linear `SoaLanes` bank
/// (e.g. Cytomic ZDF SVF, biquads, state-variable resonators):
///   `s_i[t] = sum_j mat_m[i][j] * s_j[t-1] + vec_b[i] * x[t] + bias_r[i]`
///   `y[t]   = sum_j vec_c[j]    * s_j[t]   + coeff_d  * x[t] + bias_y`
#[derive(Debug, Clone)]
pub struct LinearStateSpace {
    /// Base invariant `[f64; K]` tuples (one `Vec<SigId>` of length `K` per slot).
    pub base_invariants: Vec<Vec<SigId>>,
    /// Optional single sample-rate external input tuple of length `K` (`x[t]`).
    pub input_sigs: Option<Vec<SigId>>,
    pub mat_m: Vec<Vec<VecCoeffExpr>>,
    pub vec_b: Vec<VecCoeffExpr>,
    pub bias_r: Vec<VecCoeffExpr>,
    /// Optional fused post-feedback linear output `y[t]` replacing a downstream `StatelessChunk`.
    pub fused_output: Option<(LinearOutputForm, Vec<SigId>)>,
    /// Per-step affine form for any non-fused escaping `SoaLanes` step (`step_idx -> form`).
    pub step_outputs: Vec<(usize, LinearOutputForm)>,
}

/// A matched group of structurally isomorphic independent subgraphs packed into `[f64; K]` SoA lanes.
#[derive(Debug, Clone)]
pub struct SoaLaneGroup {
    /// Number of lanes (`2`, `4`, or `8`).
    pub width: usize,
    /// Each lane's ordered sequence of `SigId`s in lockstep (all lanes have identical length & opcode structure).
    pub lane_nodes: Vec<Vec<SigId>>,
    /// Any `RecGroup` lanes owned by this SoA group (per step in `lane_nodes`, or per rec state slot).
    pub lane_rec_states: Vec<Vec<(RecGroupId, usize)>>,
    /// Any `Delay` nodes owned by this SoA group (per delay slot, `width` delay node IDs).
    pub lane_delays: Vec<Vec<SigId>>,
    /// Optional normalized linear state-space form (`FastMath` mode only).
    pub linear_ss: Option<Box<LinearStateSpace>>,
}

/// One scheduled loop stage inside chunked `-vec` `process_block`.
#[derive(Debug, Clone)]
pub enum LoopStage {
    /// Vectorizable stateless chunk loop (`for i in 0..len`) over non-recursive sample-rate nodes.
    StatelessChunk { nodes: Vec<SigId> },
    /// Sequential recursive SCC loop (`for i in 0..len`) for coupled feedback/delay state.
    RecursiveScc {
        nodes: Vec<SigId>,
        rec_groups: Vec<RecGroupId>,
    },
    /// Parallel-lane Structure-of-Arrays loop (`for i in 0..len`, inner fixed `[f64; K]` lanes).
    SoaLanes {
        group: SoaLaneGroup,
        rec_groups: Vec<RecGroupId>,
    },
    /// Error-bounded Lookahead-4 Hillis-Steele 1-pole linear IIR stage (`FastMath` mode only).
    Lookahead1p {
        channels: Vec<lookahead_1p::Lookahead1pStageChannel>,
    },
    /// Error-bounded Lookahead-4 Block-State-Space 2-state linear biquad/SVF stage (`FastMath` mode only).
    LookaheadBq {
        channels: Vec<lookahead_bq::LookaheadBqStageChannel>,
    },
    /// Tap sink flush loop (`for i in 0..len`) for meters and display buffers.
    Taps { tap_indices: Vec<usize> },
}

/// Chunked `-vec` execution schedule for `Optimized` mode.
#[derive(Debug, Clone)]
pub struct ChunkSchedule {
    pub chunk_size: usize,
    pub stages: Vec<LoopStage>,
    /// Sample-rate nodes that cross stage boundaries and need chunk scratch `[f64; chunk_size]`.
    pub scratch_nodes: Vec<SigId>,
    /// True if scratch fits in the 16 KiB stack cap; false if preallocated in `Dsp::new()`.
    pub scratch_on_stack: bool,
    pub stack_scratch_bytes: usize,
    pub heap_scratch_bytes: usize,
    pub soa_groups: Vec<SoaLaneGroup>,
}

/// Compiled & optimized representation of a functional DSP graph.
#[derive(Debug, Clone)]
pub struct CompiledGraph {
    pub graph: SignalGraph,
    pub rates: Vec<Rate>,
    pub block_deps: Vec<BlockDeps>,
    pub intervals: Vec<Interval>,
    pub delay_plans: Vec<DelayPlan>,
    pub table_plans: Vec<RdTablePlan>,
    pub tap_plans: Vec<TapPlan>,
    /// Nodes evaluated in `init()` / `@init` (rate == `Init`).
    pub init_order: Vec<SigId>,
    /// Nodes evaluated in `apply_sliders()` / `@slider` (rate == `Block`, slider-only).
    pub slider_only_order: Vec<SigId>,
    /// Nodes evaluated in `begin_block()` / `@block` (rate == `Block`, transport-only).
    pub transport_only_order: Vec<SigId>,
    /// Nodes evaluated in BOTH `apply_sliders()` and `begin_block()` (rate == `Block`, slider+transport).
    pub slider_and_transport_order: Vec<SigId>,
    /// Topological scalar order for `process_sample` and `NormalizedScalar`.
    pub sample_order: Vec<SigId>,
    /// Optional chunked `-vec` + SoA schedule (present in `Optimized` mode).
    pub chunk_schedule: Option<ChunkSchedule>,
    /// Total JSFX memory slots required for compiler-managed delays and lookup tables.
    pub jsfx_mem_slots: u64,
    /// Persistent state bytes in native Rust `Dsp`.
    pub persistent_state_bytes: usize,
    /// Surviving functional MIDI usage summary.
    pub midi_usage: MidiUsage,
    /// True when the graph has no stateful nodes and is statically proven to produce exact `0.0`
    /// from `0.0` inputs (gates JSFX `ext_tail_size = -2` for `report.tailSamples: "none"`).
    pub stateless_silence_from_silence: bool,
    /// Summary surfaced in `Analysis::functional_dsp`.
    pub summary: FunctionalDspSummary,
    /// True when compiled in opt-in `FunctionalOptMode::FastMath` mode.
    pub fast_math: bool,
    /// Single-use sample-rate FMA (`mul_add`) fusion plans (`FastMath` mode only).
    pub fma_plans: HashMap<SigId, FmaPlan>,
    /// Sample-rate `Mul` nodes consumed into `fma_plans` (`FastMath` mode only).
    pub fma_consumed_muls: HashSet<SigId>,
    /// Optional whole-block Lookahead-4 Hillis-Steele 1-pole plan (`FastMath` mode only).
    pub lookahead_1p: Option<lookahead_1p::Lookahead1pPlan>,
    /// Optional whole-block Lookahead-4 Block-State-Space 2-state biquad plan (`FastMath` mode only).
    pub lookahead_bq: Option<lookahead_bq::LookaheadBqPlan>,
}

/// Node counts per rate tier for `Analysis`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RateTierCounts {
    pub constant: usize,
    pub init: usize,
    pub block_slider: usize,
    pub block_transport: usize,
    pub block_mixed: usize,
    pub sample: usize,
}

/// Summary of one compiler-managed delay line for `Analysis`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DelayLineSummary {
    pub max_delay: usize,
    pub storage: &'static str,
    pub saturation_elided: bool,
    pub shared_with_feedback: bool,
}

/// Memory footprint summary for `Analysis`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct MemoryFootprintSummary {
    pub persistent_state_bytes: usize,
    pub stack_scratch_bytes: usize,
    pub preallocated_scratch_bytes: usize,
    pub jsfx_mem_slots: u64,
}

/// Public summary exposed on `Analysis::functional_dsp`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct FunctionalDspSummary {
    pub compliant: bool,
    pub num_inputs: usize,
    pub num_outputs: usize,
    pub rates: RateTierCounts,
    pub delay_lines: Vec<DelayLineSummary>,
    pub rdtable_count: usize,
    pub feedback_groups: usize,
    pub memory: MemoryFootprintSummary,
    pub chunk_size: usize,
    pub loop_split_count: usize,
    pub stateless_loop_count: usize,
    pub recursive_loop_count: usize,
    pub soa_lane_groups: Vec<usize>,
    pub lookahead_biquads: usize,
}

// ---------------------------------------------------------------------------
// Unified functional numeric contract (shared by folding, Rust, and JSFX)
// ---------------------------------------------------------------------------

/// Unified truthiness: non-zero and non-NaN (exact `0.0` or `1.0` results for comparisons).
#[inline]
pub fn truthy(x: f64) -> bool {
    x != 0.0 && !x.is_nan()
}

/// Unified index conversion & saturation in `f64` before narrowing to `usize`.
///
/// 1. Non-finite (`NaN`, `±Inf`) -> `0.0`
/// 2. Finite -> truncate toward zero in `f64`
/// 3. Clamp to `[0.0, upper as f64]` in `f64` (handles `1e30`, `-1e30` deterministically)
/// 4. Narrow to `usize`
#[inline]
pub fn saturate_index_f64(idx: f64, upper: usize) -> usize {
    if !idx.is_finite() {
        return 0;
    }
    let t = idx.trunc();
    if t <= 0.0 {
        0
    } else {
        let u = upper as f64;
        if t >= u {
            upper
        } else {
            t as usize
        }
    }
}

/// Unified unary evaluation under the functional numeric contract.
pub fn eval_unary(op: UnaryOp, a: f64) -> f64 {
    match op {
        UnaryOp::Neg => -a,
        UnaryOp::Not => {
            if truthy(a) {
                0.0
            } else {
                1.0
            }
        }
        UnaryOp::BitNot => (!(a as i64)) as f64,
    }
}

/// Unified binary evaluation under the functional numeric contract.
pub fn eval_binary(op: BinaryOp, a: f64, b: f64) -> f64 {
    match op {
        BinaryOp::Add => a + b,
        BinaryOp::Sub => a - b,
        BinaryOp::Mul => a * b,
        BinaryOp::Div => {
            if b == 0.0 {
                0.0
            } else {
                a / b
            }
        }
        BinaryOp::Mod => {
            if b == 0.0 {
                0.0
            } else {
                a % b
            }
        }
        BinaryOp::Pow => a.powf(b),
        BinaryOp::Eq => if a == b { 1.0 } else { 0.0 },
        BinaryOp::Ne => if a != b { 1.0 } else { 0.0 },
        BinaryOp::Lt => if a < b { 1.0 } else { 0.0 },
        BinaryOp::Le => if a <= b { 1.0 } else { 0.0 },
        BinaryOp::Gt => if a > b { 1.0 } else { 0.0 },
        BinaryOp::Ge => if a >= b { 1.0 } else { 0.0 },
        BinaryOp::BitAnd => ((a as i64) & (b as i64)) as f64,
        BinaryOp::BitOr => ((a as i64) | (b as i64)) as f64,
        BinaryOp::BitXor => ((a as i64) ^ (b as i64)) as f64,
        BinaryOp::Shl => {
            let shift = ((b as i64) as u32) & 63;
            (((a as i64) as u64) << shift) as i64 as f64
        }
        BinaryOp::Shr => {
            let shift = ((b as i64) as u32) & 63;
            ((a as i64) >> shift) as f64
        }
    }
}

/// Unified unary math evaluation under the functional numeric contract.
pub fn eval_math1(f: MathFn1, x: f64) -> f64 {
    match f {
        MathFn1::Sin => x.sin(),
        MathFn1::Cos => x.cos(),
        MathFn1::Tan => x.tan(),
        MathFn1::Asin => x.asin(),
        MathFn1::Acos => x.acos(),
        MathFn1::Atan => x.atan(),
        MathFn1::Sqrt => {
            if x < 0.0 {
                0.0
            } else {
                x.sqrt()
            }
        }
        MathFn1::Exp => x.exp(),
        MathFn1::Log => {
            if x > 0.0 {
                x.ln()
            } else {
                0.0
            }
        }
        MathFn1::Log10 => {
            if x > 0.0 {
                x.log10()
            } else {
                0.0
            }
        }
        MathFn1::Log2 => {
            if x > 0.0 {
                x.log2()
            } else {
                0.0
            }
        }
        MathFn1::Abs => x.abs(),
        MathFn1::Sign => {
            if x > 0.0 {
                1.0
            } else if x < 0.0 {
                -1.0
            } else {
                0.0
            }
        }
        MathFn1::Floor => x.floor(),
        MathFn1::Ceil => x.ceil(),
        MathFn1::Round => x.round(),
        MathFn1::Trunc => x.trunc(),
        MathFn1::InvSqrt => {
            if x > 0.0 {
                1.0 / x.sqrt()
            } else {
                0.0
            }
        }
        MathFn1::Sqr => x * x,
    }
}

/// Unified binary math evaluation under the functional numeric contract.
pub fn eval_math2(f: MathFn2, a: f64, b: f64) -> f64 {
    match f {
        MathFn2::Atan2 => a.atan2(b),
        MathFn2::Pow => a.powf(b),
        MathFn2::Min => f64::min(a, b),
        MathFn2::Max => f64::max(a, b),
    }
}

/// Returns `true` if `v` is an exact finite normal power of two whose reciprocal `1.0 / v`
/// is also exact and normal (so `x / v` is bit-identical to `x * (1.0 / v)` for all IEEE `f64`).
pub fn is_exact_normal_pow2(v: f64) -> bool {
    if !v.is_finite() || v == 0.0 {
        return false;
    }
    let abs = v.abs();
    let bits = abs.to_bits();
    let mantissa = bits & ((1u64 << 52) - 1);
    let exp = (bits >> 52) & 0x7FF;
    // Normal exponent range where reciprocal is also normal: 1..=2045 (bias 1023 -> 2046 - exp in 1..=2045)
    mantissa == 0 && (2..=2045).contains(&exp)
}
