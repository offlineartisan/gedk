//! Automatic Lookahead-4 Block-State-Space BiQuad / 2nd-Order Linear IIR Detection
//! (`FunctionalOptMode::FastMath`).
//!
//! Detects delay-free 2-state linear recurrences in `SignalGraph::rec_groups`:
//!   `s0[t+1] = m00 * s0[t] + m01 * s1[t] + g0 * x[t]`
//!   `s1[t+1] = m10 * s0[t] + m11 * s1[t] + g1 * x[t]`
//! with block-rate (`Rate <= Block`) coefficients and linear output(s)
//!   `y[t] = c0 * s0[t] + c1 * s1[t] + d * x[t]`.
//!
//! Automatically captures:
//! - Transposed Direct Form II (DF2T) biquads (both 2-state + `z1(st[0])` and 3-lane output-carrying)
//! - Direct Form I & II biquads
//! - Mono / stereo TPT / Cytomic ZDF SVFs and arbitrary 2×2 linear state-space filters
//! - Cascaded serial multi-band EQs (stage-level lowering with post-stage linear output fusion)
//!
//! Lowers matched filters to Lookahead-4 Block-State-Space (`M^2, M^3, M^4` precomputed once
//! per block, advancing 4 output samples in parallel per 2×2 state recurrence step with a clean
//! `n % 4` scalar tail).

use std::collections::{HashMap, HashSet};

use super::lookahead_1p::{CoeffExpr, coeff_from_node};
use super::{
    BinaryOp, DelayPlan, DelayStorage, MidiUsage, Rate, RecGroupId, SigId, SigNode, SignalGraph,
    UnaryOp,
};

/// Upper bound on symbolic `CoeffExpr` node count to prevent pathological blowup.
const MAX_COEFF_EXPR_NODES: usize = 256;

/// Canonical linear output combination `y[t] = c0 * s0[t] + c1 * s1[t] + d * x[t]`.
#[derive(Debug, Clone)]
pub struct LookaheadBqOutputForm {
    pub c0: CoeffExpr,
    pub c1: CoeffExpr,
    pub d: CoeffExpr,
}

/// Stage-level output specification for one Lookahead-4 2-state channel (1 or 2 linear outputs).
#[derive(Debug, Clone)]
pub enum LookaheadBqStageOutput {
    Single {
        output_node: SigId,
        form: LookaheadBqOutputForm,
    },
    Dual {
        output_node_a: SigId,
        form_a: LookaheadBqOutputForm,
        output_node_b: SigId,
        form_b: LookaheadBqOutputForm,
    },
}

/// Whole-block output specification for one Lookahead-4 2-state channel.
#[derive(Debug, Clone)]
pub enum LookaheadBqBlockOutput {
    Single {
        output_ch: usize,
        dup_outputs: Vec<usize>,
        form: LookaheadBqOutputForm,
    },
    Dual {
        output_ch_a: usize,
        dup_a: Vec<usize>,
        form_a: LookaheadBqOutputForm,
        output_ch_b: usize,
        dup_b: Vec<usize>,
        form_b: LookaheadBqOutputForm,
    },
}

/// One whole-block Lookahead-4 Block-State-Space 2-state channel.
#[derive(Debug, Clone)]
pub struct LookaheadBqChannel {
    pub rec_group: RecGroupId,
    /// Active `(s0, s1)` lane indices inside `rec_group`.
    pub state_lanes: [usize; 2],
    /// Optional dead-`RecPrev` output-only lane index (for 3-lane DF2T `feedback`).
    pub dead_output_lane: Option<usize>,
    pub input_ch: usize,
    pub m: [[CoeffExpr; 2]; 2],
    pub g: [CoeffExpr; 2],
    pub output: LookaheadBqBlockOutput,
}

/// Whole-block Lookahead-4 Block-State-Space plan (zero chunking overhead, zero scratch copies).
#[derive(Debug, Clone)]
pub struct LookaheadBqPlan {
    pub k_factor: usize,
    pub channels: Vec<LookaheadBqChannel>,
}

/// One stage-level Lookahead-4 Block-State-Space 2-state channel inside `ChunkSchedule`.
#[derive(Debug, Clone)]
pub struct LookaheadBqStageChannel {
    pub rec_group: RecGroupId,
    pub state_lanes: [usize; 2],
    pub dead_output_lane: Option<usize>,
    pub src_node: SigId,
    pub m: [[CoeffExpr; 2]; 2],
    pub g: [CoeffExpr; 2],
    pub output: LookaheadBqStageOutput,
}

impl LookaheadBqStageChannel {
    pub fn output_nodes(&self) -> Vec<SigId> {
        match &self.output {
            LookaheadBqStageOutput::Single { output_node, .. } => vec![*output_node],
            LookaheadBqStageOutput::Dual {
                output_node_a,
                output_node_b,
                ..
            } => vec![*output_node_a, *output_node_b],
        }
    }
}

fn coeff_is_zero(c: &CoeffExpr) -> bool {
    matches!(c, CoeffExpr::Const(v) if *v == 0.0)
}

fn coeff_size(c: &CoeffExpr) -> usize {
    match c {
        CoeffExpr::Const(_) | CoeffExpr::Node(_) => 1,
        CoeffExpr::Neg(a) => 1 + coeff_size(a),
        CoeffExpr::Add(a, b) | CoeffExpr::Sub(a, b) | CoeffExpr::Mul(a, b) => {
            1 + coeff_size(a) + coeff_size(b)
        }
    }
}

fn coeff_size_ok(c: &CoeffExpr) -> bool {
    coeff_size(c) <= MAX_COEFF_EXPR_NODES
}

/// Exact affine linear form `c0 * s0 + c1 * s1 + d * src + bias`.
#[derive(Debug, Clone)]
struct Affine2<S: Copy + Eq> {
    c0: CoeffExpr,
    c1: CoeffExpr,
    src: Option<(S, CoeffExpr)>,
    bias: CoeffExpr,
}

impl<S: Copy + Eq> Affine2<S> {
    fn pure_coeff(k: CoeffExpr) -> Self {
        Self {
            c0: CoeffExpr::Const(0.0),
            c1: CoeffExpr::Const(0.0),
            src: None,
            bias: k.simplify(),
        }
    }

    fn state(idx: usize) -> Self {
        Self {
            c0: CoeffExpr::Const(if idx == 0 { 1.0 } else { 0.0 }),
            c1: CoeffExpr::Const(if idx == 1 { 1.0 } else { 0.0 }),
            src: None,
            bias: CoeffExpr::Const(0.0),
        }
    }

    fn input(s: S) -> Self {
        Self {
            c0: CoeffExpr::Const(0.0),
            c1: CoeffExpr::Const(0.0),
            src: Some((s, CoeffExpr::Const(1.0))),
            bias: CoeffExpr::Const(0.0),
        }
    }

    fn within_size_budget(&self) -> bool {
        coeff_size_ok(&self.c0)
            && coeff_size_ok(&self.c1)
            && coeff_size_ok(&self.bias)
            && self
                .src
                .as_ref()
                .is_none_or(|(_, c)| coeff_size_ok(c))
    }

    fn neg(self) -> Option<Self> {
        let out = Self {
            c0: self.c0.neg(),
            c1: self.c1.neg(),
            src: self.src.map(|(s, c)| (s, c.neg())),
            bias: self.bias.neg(),
        };
        out.within_size_budget().then_some(out)
    }

    fn scale(self, factor: CoeffExpr) -> Option<Self> {
        if coeff_is_zero(&factor) {
            return Some(Self::pure_coeff(CoeffExpr::Const(0.0)));
        }
        let src = self.src.and_then(|(s, c)| {
            let nc = c.mul(factor.clone());
            if coeff_is_zero(&nc) {
                None
            } else {
                Some((s, nc))
            }
        });
        let out = Self {
            c0: self.c0.mul(factor.clone()),
            c1: self.c1.mul(factor.clone()),
            src,
            bias: self.bias.mul(factor),
        };
        out.within_size_budget().then_some(out)
    }

    fn combine_add(self, rhs: Self) -> Option<Self> {
        let src = match (self.src, rhs.src) {
            (None, x) | (x, None) => x,
            (Some((s1, k1)), Some((s2, k2))) if s1 == s2 => {
                let k = k1.add(k2);
                if coeff_is_zero(&k) {
                    None
                } else {
                    Some((s1, k))
                }
            }
            _ => return None,
        };
        let out = Self {
            c0: self.c0.add(rhs.c0),
            c1: self.c1.add(rhs.c1),
            src,
            bias: self.bias.add(rhs.bias),
        };
        out.within_size_budget().then_some(out)
    }

    fn combine_sub(self, rhs: Self) -> Option<Self> {
        let src = match (self.src, rhs.src) {
            (x, None) => x,
            (None, Some((s2, k2))) => Some((s2, k2.neg())),
            (Some((s1, k1)), Some((s2, k2))) if s1 == s2 => {
                let k = k1.sub(k2);
                if coeff_is_zero(&k) {
                    None
                } else {
                    Some((s1, k))
                }
            }
            _ => return None,
        };
        let out = Self {
            c0: self.c0.sub(rhs.c0),
            c1: self.c1.sub(rhs.c1),
            src,
            bias: self.bias.sub(rhs.bias),
        };
        out.within_size_budget().then_some(out)
    }

    fn uses_state(&self) -> bool {
        !coeff_is_zero(&self.c0) || !coeff_is_zero(&self.c1)
    }
}

/// Identifies the two active state lanes `[l0, l1]` of `rg` (and optional dead output-only lane
/// when `rg.width == 3` and exactly 2 lanes are read via `RecPrev` / `shared_rec`).
fn identify_2state_lanes(
    g: &SignalGraph,
    delay_map: &HashMap<SigId, &DelayPlan>,
    rg_id: RecGroupId,
) -> Option<([usize; 2], Option<usize>)> {
    let rg = &g.rec_groups[rg_id.0];
    match rg.width {
        2 => Some(([0, 1], None)),
        3 => {
            let mut lane_read = [false; 3];
            for (i, node) in g.nodes.iter().enumerate() {
                match node {
                    SigNode::RecPrev { group, lane } if *group == rg_id => {
                        if *lane < 3 {
                            lane_read[*lane] = true;
                        }
                    }
                    SigNode::Delay { .. } => {
                        if let Some(dp) = delay_map.get(&SigId(i))
                            && let Some((group, lane)) = dp.shared_rec
                            && group == rg_id
                            && lane < 3
                        {
                            lane_read[lane] = true;
                        }
                    }
                    _ => {}
                }
            }
            let read_lanes: Vec<usize> = (0..3).filter(|&l| lane_read[l]).collect();
            if read_lanes.len() == 2 {
                let dead = (0..3).find(|&l| !lane_read[l]).unwrap();
                Some(([read_lanes[0], read_lanes[1]], Some(dead)))
            } else {
                None
            }
        }
        _ => None,
    }
}

fn lane_to_state_slot(state_lanes: [usize; 2], lane: usize) -> Option<usize> {
    if lane == state_lanes[0] {
        Some(0)
    } else if lane == state_lanes[1] {
        Some(1)
    } else {
        None
    }
}

/// Extracts exact affine form `c0 * s0 + c1 * s1 + d * Input(ch) + bias` across the whole graph
/// for a single `RecGroup` `rg` (used by whole-block `plan_lookahead_bq`).
///
/// When `allow_next_unfold` is true, `rg.next[state_lanes[0/1]]` (or `dead_output_lane`) can be
/// unfolded via their already-extracted affine forms so post-feedback output expressions work
/// identically to pre-update expressions.
#[allow(clippy::too_many_arguments)]
fn extract_affine2_whole(
    g: &SignalGraph,
    rates: &[Rate],
    delay_map: &HashMap<SigId, &DelayPlan>,
    rg_id: RecGroupId,
    state_lanes: [usize; 2],
    id: SigId,
    memo: &mut HashMap<SigId, Option<Affine2<usize>>>,
) -> Option<Affine2<usize>> {
    if let Some(cached) = memo.get(&id) {
        return cached.clone();
    }
    let res = if rates[id.0] <= Rate::Block {
        Some(Affine2::pure_coeff(coeff_from_node(g, id)))
    } else {
        match g.node(id) {
            SigNode::RecPrev { group, lane } => {
                if *group == rg_id {
                    lane_to_state_slot(state_lanes, *lane).map(Affine2::state)
                } else {
                    None
                }
            }
            SigNode::Input(ch) => Some(Affine2::input(*ch)),
            SigNode::Delay { input, .. } => {
                let dp = delay_map.get(&id)?;
                if let Some((group, lane)) = dp.shared_rec {
                    if group == rg_id {
                        lane_to_state_slot(state_lanes, lane).map(Affine2::state)
                    } else {
                        None
                    }
                } else if dp.storage == DelayStorage::Zero {
                    extract_affine2_whole(g, rates, delay_map, rg_id, state_lanes, *input, memo)
                } else {
                    None
                }
            }
            SigNode::Unary(UnaryOp::Neg, a) => {
                extract_affine2_whole(g, rates, delay_map, rg_id, state_lanes, *a, memo)
                    .and_then(Affine2::neg)
            }
            SigNode::Binary(BinaryOp::Mul, a, b) => {
                if rates[a.0] <= Rate::Block {
                    extract_affine2_whole(g, rates, delay_map, rg_id, state_lanes, *b, memo)
                        .and_then(|f| f.scale(coeff_from_node(g, *a)))
                } else if rates[b.0] <= Rate::Block {
                    extract_affine2_whole(g, rates, delay_map, rg_id, state_lanes, *a, memo)
                        .and_then(|f| f.scale(coeff_from_node(g, *b)))
                } else {
                    None
                }
            }
            SigNode::Binary(BinaryOp::Add, a, b) => {
                let la = extract_affine2_whole(g, rates, delay_map, rg_id, state_lanes, *a, memo)?;
                let lb = extract_affine2_whole(g, rates, delay_map, rg_id, state_lanes, *b, memo)?;
                la.combine_add(lb)
            }
            SigNode::Binary(BinaryOp::Sub, a, b) => {
                let la = extract_affine2_whole(g, rates, delay_map, rg_id, state_lanes, *a, memo)?;
                let lb = extract_affine2_whole(g, rates, delay_map, rg_id, state_lanes, *b, memo)?;
                la.combine_sub(lb)
            }
            _ => None,
        }
    };
    memo.insert(id, res.clone());
    res
}

/// Unfolds a pure stateless external node `id` (outside `allowed_set`) through linear scaling
/// (`Neg`, `Mul` by `Rate <= Block`, `DelayStorage::Zero`) and same-source `Add`/`Sub` so that
/// CSE-hoisted `b0 * x`, `b1 * x`, `b2 * x` all resolve to the single underlying input `x`.
fn unfold_external_linear(
    g: &SignalGraph,
    rates: &[Rate],
    delay_map: &HashMap<SigId, &DelayPlan>,
    id: SigId,
    memo: &mut HashMap<SigId, Affine2<SigId>>,
) -> Affine2<SigId> {
    if let Some(cached) = memo.get(&id) {
        return cached.clone();
    }
    let res = if rates[id.0] <= Rate::Block {
        Affine2::pure_coeff(coeff_from_node(g, id))
    } else {
        match g.node(id) {
            SigNode::Unary(UnaryOp::Neg, a) => unfold_external_linear(g, rates, delay_map, *a, memo)
                .neg()
                .unwrap_or_else(|| Affine2::input(id)),
            SigNode::Binary(BinaryOp::Mul, a, b) => {
                if rates[a.0] <= Rate::Block {
                    unfold_external_linear(g, rates, delay_map, *b, memo)
                        .scale(coeff_from_node(g, *a))
                        .unwrap_or_else(|| Affine2::input(id))
                } else if rates[b.0] <= Rate::Block {
                    unfold_external_linear(g, rates, delay_map, *a, memo)
                        .scale(coeff_from_node(g, *b))
                        .unwrap_or_else(|| Affine2::input(id))
                } else {
                    Affine2::input(id)
                }
            }
            SigNode::Binary(BinaryOp::Add, a, b) => {
                let la = unfold_external_linear(g, rates, delay_map, *a, memo);
                let lb = unfold_external_linear(g, rates, delay_map, *b, memo);
                if la.bias.is_zero() && lb.bias.is_zero() {
                    la.combine_add(lb).unwrap_or_else(|| Affine2::input(id))
                } else {
                    Affine2::input(id)
                }
            }
            SigNode::Binary(BinaryOp::Sub, a, b) => {
                let la = unfold_external_linear(g, rates, delay_map, *a, memo);
                let lb = unfold_external_linear(g, rates, delay_map, *b, memo);
                if la.bias.is_zero() && lb.bias.is_zero() {
                    la.combine_sub(lb).unwrap_or_else(|| Affine2::input(id))
                } else {
                    Affine2::input(id)
                }
            }
            SigNode::Delay { input, .. } => {
                if let Some(dp) = delay_map.get(&id)
                    && dp.shared_rec.is_none()
                    && dp.storage == DelayStorage::Zero
                {
                    unfold_external_linear(g, rates, delay_map, *input, memo)
                } else {
                    Affine2::input(id)
                }
            }
            _ => Affine2::input(id),
        }
    };
    memo.insert(id, res.clone());
    res
}

/// Extracts exact affine form `c0 * s0 + c1 * s1 + d * ext_sig + bias` inside `allowed_set`
/// (with linear unfolding across external upstream stateless scaling nodes).
#[allow(clippy::too_many_arguments)]
fn extract_affine2_stage(
    g: &SignalGraph,
    rates: &[Rate],
    delay_map: &HashMap<SigId, &DelayPlan>,
    rg_id: RecGroupId,
    state_lanes: [usize; 2],
    id: SigId,
    allowed_set: &HashSet<SigId>,
    memo: &mut HashMap<SigId, Option<Affine2<SigId>>>,
    ext_memo: &mut HashMap<SigId, Affine2<SigId>>,
) -> Option<Affine2<SigId>> {
    if let Some(cached) = memo.get(&id) {
        return cached.clone();
    }
    let res = if rates[id.0] <= Rate::Block {
        Some(Affine2::pure_coeff(coeff_from_node(g, id)))
    } else if !allowed_set.contains(&id) {
        Some(unfold_external_linear(g, rates, delay_map, id, ext_memo))
    } else {
        match g.node(id) {
            SigNode::RecPrev { group, lane } => {
                if *group == rg_id {
                    lane_to_state_slot(state_lanes, *lane).map(Affine2::state)
                } else {
                    None
                }
            }
            SigNode::Delay { input, .. } => {
                let dp = delay_map.get(&id)?;
                if let Some((group, lane)) = dp.shared_rec {
                    if group == rg_id {
                        lane_to_state_slot(state_lanes, lane).map(Affine2::state)
                    } else {
                        None
                    }
                } else if dp.storage == DelayStorage::Zero {
                    extract_affine2_stage(
                        g,
                        rates,
                        delay_map,
                        rg_id,
                        state_lanes,
                        *input,
                        allowed_set,
                        memo,
                        ext_memo,
                    )
                } else {
                    None
                }
            }
            SigNode::Unary(UnaryOp::Neg, a) => extract_affine2_stage(
                g,
                rates,
                delay_map,
                rg_id,
                state_lanes,
                *a,
                allowed_set,
                memo,
                ext_memo,
            )
            .and_then(Affine2::neg),
            SigNode::Binary(BinaryOp::Mul, a, b) => {
                if rates[a.0] <= Rate::Block {
                    extract_affine2_stage(
                        g,
                        rates,
                        delay_map,
                        rg_id,
                        state_lanes,
                        *b,
                        allowed_set,
                        memo,
                        ext_memo,
                    )
                    .and_then(|f| f.scale(coeff_from_node(g, *a)))
                } else if rates[b.0] <= Rate::Block {
                    extract_affine2_stage(
                        g,
                        rates,
                        delay_map,
                        rg_id,
                        state_lanes,
                        *a,
                        allowed_set,
                        memo,
                        ext_memo,
                    )
                    .and_then(|f| f.scale(coeff_from_node(g, *b)))
                } else {
                    None
                }
            }
            SigNode::Binary(BinaryOp::Add, a, b) => {
                let la = extract_affine2_stage(
                    g,
                    rates,
                    delay_map,
                    rg_id,
                    state_lanes,
                    *a,
                    allowed_set,
                    memo,
                    ext_memo,
                )?;
                let lb = extract_affine2_stage(
                    g,
                    rates,
                    delay_map,
                    rg_id,
                    state_lanes,
                    *b,
                    allowed_set,
                    memo,
                    ext_memo,
                )?;
                la.combine_add(lb)
            }
            SigNode::Binary(BinaryOp::Sub, a, b) => {
                let la = extract_affine2_stage(
                    g,
                    rates,
                    delay_map,
                    rg_id,
                    state_lanes,
                    *a,
                    allowed_set,
                    memo,
                    ext_memo,
                )?;
                let lb = extract_affine2_stage(
                    g,
                    rates,
                    delay_map,
                    rg_id,
                    state_lanes,
                    *b,
                    allowed_set,
                    memo,
                    ext_memo,
                )?;
                la.combine_sub(lb)
            }
            _ => None,
        }
    };
    memo.insert(id, res.clone());
    res
}

/// Validates and extracts `(m, g, common_src)` from two next-state affine forms.
fn finalize_state_transition<S: Copy + Eq>(
    f0: Affine2<S>,
    f1: Affine2<S>,
) -> Option<([[CoeffExpr; 2]; 2], [CoeffExpr; 2], S)> {
    if !coeff_is_zero(&f0.bias) || !coeff_is_zero(&f1.bias) {
        return None;
    }
    // Must actually use state (not a purely feedforward expression).
    if !f0.uses_state() && !f1.uses_state() {
        return None;
    }
    let (src, g0, g1) = match (f0.src, f1.src) {
        (Some((s0, k0)), Some((s1, k1))) if s0 == s1 => (s0, k0, k1),
        (Some((s0, k0)), None) => (s0, k0, CoeffExpr::Const(0.0)),
        (None, Some((s1, k1))) => (s1, CoeffExpr::Const(0.0), k1),
        _ => return None,
    };
    let m = [[f0.c0, f0.c1], [f1.c0, f1.c1]];
    let g = [g0, g1];
    Some((m, g, src))
}

/// Converts an extracted output affine form into `LookaheadBqOutputForm` checking zero bias and
/// matching input source `expected_src`.
fn finalize_output_form<S: Copy + Eq>(
    f: Affine2<S>,
    expected_src: S,
) -> Option<LookaheadBqOutputForm> {
    if !coeff_is_zero(&f.bias) {
        return None;
    }
    let d = match f.src {
        None => CoeffExpr::Const(0.0),
        Some((s, k)) if s == expected_src => k,
        Some(_) => return None,
    };
    Some(LookaheadBqOutputForm {
        c0: f.c0,
        c1: f.c1,
        d,
    })
}

/// Detects pure whole-graph 1..=2 channel delay-free 2-state linear biquad / SVF graphs eligible
/// for direct whole-block Lookahead-4 Block-State-Space lowering (zero chunking, zero scratch).
///
/// Leaves 4+ parallel lane banks (e.g. Quad SVF) untouched so `SoaLanes` + `DirectLssFastPath`
/// can vectorize across lanes.
pub fn plan_lookahead_bq(
    g: &SignalGraph,
    rates: &[Rate],
    delay_plans: &[DelayPlan],
    midi_usage: &MidiUsage,
) -> Option<LookaheadBqPlan> {
    if !g.taps.is_empty() || g.report.gain_reduction_db.is_some() || !midi_usage.is_empty() {
        return None;
    }
    if delay_plans
        .iter()
        .any(|dp| !matches!(dp.storage, DelayStorage::Zero))
    {
        return None;
    }
    if g.rec_groups.is_empty() || g.rec_groups.len() > 2 || g.outputs.is_empty() {
        return None;
    }

    let delay_map: HashMap<SigId, &DelayPlan> =
        delay_plans.iter().map(|dp| (dp.node, dp)).collect();

    struct ExtractedRg {
        rg_id: RecGroupId,
        state_lanes: [usize; 2],
        dead_output_lane: Option<usize>,
        input_ch: usize,
        m: [[CoeffExpr; 2]; 2],
        g: [CoeffExpr; 2],
    }

    let mut extracted_rgs: Vec<ExtractedRg> = Vec::with_capacity(g.rec_groups.len());
    for rg in &g.rec_groups {
        let (state_lanes, dead_output_lane) = identify_2state_lanes(g, &delay_map, rg.id)?;
        let mut memo = HashMap::new();
        let f0 = extract_affine2_whole(
            g,
            rates,
            &delay_map,
            rg.id,
            state_lanes,
            rg.next[state_lanes[0]],
            &mut memo,
        )?;
        let f1 = extract_affine2_whole(
            g,
            rates,
            &delay_map,
            rg.id,
            state_lanes,
            rg.next[state_lanes[1]],
            &mut memo,
        )?;
        let (m, gv, input_ch) = finalize_state_transition(f0, f1)?;
        extracted_rgs.push(ExtractedRg {
            rg_id: rg.id,
            state_lanes,
            dead_output_lane,
            input_ch,
            m,
            g: gv,
        });
    }

    // Match every graph output channel to exactly one extracted `RecGroup`.
    // Per RecGroup: collect distinct output `SigId`s (1 or 2) + their target output channel indices.
    let mut rg_outputs: Vec<Vec<(SigId, LookaheadBqOutputForm, Vec<usize>)>> =
        vec![Vec::new(); extracted_rgs.len()];

    for (out_ch, &out_id) in g.outputs.iter().enumerate() {
        let mut matched_rg: Option<(usize, LookaheadBqOutputForm)> = None;
        for (r_idx, erg) in extracted_rgs.iter().enumerate() {
            let mut memo = HashMap::new();
            if let Some(aff) = extract_affine2_whole(
                g,
                rates,
                &delay_map,
                erg.rg_id,
                erg.state_lanes,
                out_id,
                &mut memo,
            ) && aff.uses_state()
                && let Some(form) = finalize_output_form(aff, erg.input_ch)
            {
                if matched_rg.is_some() {
                    return None;
                }
                matched_rg = Some((r_idx, form));
            }
        }
        let (r_idx, form) = matched_rg?;
        let list = &mut rg_outputs[r_idx];
        if let Some(existing) = list.iter_mut().find(|(sid, _, _)| *sid == out_id) {
            existing.2.push(out_ch);
        } else {
            list.push((out_id, form, vec![out_ch]));
        }
    }

    let mut channels = Vec::with_capacity(extracted_rgs.len());
    for (erg, mut outs) in extracted_rgs.into_iter().zip(rg_outputs) {
        let output = match outs.len() {
            1 => {
                let (_, form, chs) = outs.pop().unwrap();
                LookaheadBqBlockOutput::Single {
                    output_ch: chs[0],
                    dup_outputs: chs[1..].to_vec(),
                    form,
                }
            }
            2 => {
                let (_, form_b, chs_b) = outs.pop().unwrap();
                let (_, form_a, chs_a) = outs.pop().unwrap();
                LookaheadBqBlockOutput::Dual {
                    output_ch_a: chs_a[0],
                    dup_a: chs_a[1..].to_vec(),
                    form_a,
                    output_ch_b: chs_b[0],
                    dup_b: chs_b[1..].to_vec(),
                    form_b,
                }
            }
            _ => return None,
        };
        channels.push(LookaheadBqChannel {
            rec_group: erg.rg_id,
            state_lanes: erg.state_lanes,
            dead_output_lane: erg.dead_output_lane,
            input_ch: erg.input_ch,
            m: erg.m,
            g: erg.g,
            output,
        });
    }

    Some(LookaheadBqPlan {
        k_factor: 4,
        channels,
    })
}

fn direct_deps_local(node: &SigNode) -> Vec<SigId> {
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

struct LaneCore {
    rg_id: RecGroupId,
    state_lanes: [usize; 2],
    dead_output_lane: Option<usize>,
    src_node: SigId,
    m: [[CoeffExpr; 2]; 2],
    g: [CoeffExpr; 2],
    lane_set: HashSet<SigId>,
}

/// Attempts to match a 1..=2 channel recursive stage (`RecursiveScc` or `SoaLanes` with `width <= 2`)
/// as delay-free 2-state linear Lookahead-4 Block-State-Space channel(s), optionally fusing
/// linear output reconstruction nodes from an immediately-following `StatelessChunk`.
///
/// Returns `(channels, consumed_post_nodes)` on success.
#[allow(clippy::too_many_arguments)]
pub fn try_match_stage_lookahead_bq(
    g: &SignalGraph,
    rates: &[Rate],
    delay_plans: &[DelayPlan],
    lane_node_lists: &[Vec<SigId>],
    rec_groups: &[RecGroupId],
    escaping_nodes: &HashSet<SigId>,
    post_nodes: Option<&[SigId]>,
    stage_escapes_only_to_post: bool,
) -> Option<(Vec<LookaheadBqStageChannel>, HashSet<SigId>)> {
    let n_lanes = lane_node_lists.len();
    if n_lanes == 0 || n_lanes > 2 || rec_groups.len() != n_lanes {
        return None;
    }

    let delay_map: HashMap<SigId, &DelayPlan> =
        delay_plans.iter().map(|dp| (dp.node, dp)).collect();

    let all_stage_nodes: HashSet<SigId> = lane_node_lists.iter().flatten().copied().collect();
    // Reject if any non-zero delay belongs to this stage.
    for dp in delay_plans {
        if all_stage_nodes.contains(&dp.node) && !matches!(dp.storage, DelayStorage::Zero) {
            return None;
        }
    }

    let mut cores = Vec::with_capacity(n_lanes);
    for (l_idx, &rg_id) in rec_groups.iter().enumerate() {
        let (state_lanes, dead_output_lane) = identify_2state_lanes(g, &delay_map, rg_id)?;
        let lane_set: HashSet<SigId> = lane_node_lists[l_idx].iter().copied().collect();
        let rg = &g.rec_groups[rg_id.0];
        let mut memo = HashMap::new();
        let mut ext_memo = HashMap::new();
        let f0 = extract_affine2_stage(
            g,
            rates,
            &delay_map,
            rg_id,
            state_lanes,
            rg.next[state_lanes[0]],
            &lane_set,
            &mut memo,
            &mut ext_memo,
        )?;
        let f1 = extract_affine2_stage(
            g,
            rates,
            &delay_map,
            rg_id,
            state_lanes,
            rg.next[state_lanes[1]],
            &lane_set,
            &mut memo,
            &mut ext_memo,
        )?;
        let (m, gv, src_node) = finalize_state_transition(f0, f1)?;
        cores.push(LaneCore {
            rg_id,
            state_lanes,
            dead_output_lane,
            src_node,
            m,
            g: gv,
            lane_set,
        });
    }

    // Attempt Case A: Fuse linear output reconstruction from immediately-following `StatelessChunk`.
    if stage_escapes_only_to_post
        && let Some(p_nodes) = post_nodes
        && let Some((channels, consumed)) = try_fuse_post_outputs(
            g,
            rates,
            &delay_map,
            &cores,
            p_nodes,
            escaping_nodes,
        )
    {
        return Some((channels, consumed));
    }

    // Case B: Direct stage escaping outputs (1 or 2 linear outputs per lane inside `lane_set`).
    let mut channels = Vec::with_capacity(n_lanes);
    for core in cores {
        let mut esc_in_lane: Vec<SigId> = core
            .lane_set
            .iter()
            .copied()
            .filter(|sid| escaping_nodes.contains(sid))
            .collect();
        esc_in_lane.sort_unstable();
        if esc_in_lane.is_empty() || esc_in_lane.len() > 2 {
            return None;
        }
        let mut memo = HashMap::new();
        let mut ext_memo = HashMap::new();
        let mut forms = Vec::with_capacity(esc_in_lane.len());
        for &eid in &esc_in_lane {
            let aff = extract_affine2_stage(
                g,
                rates,
                &delay_map,
                core.rg_id,
                core.state_lanes,
                eid,
                &core.lane_set,
                &mut memo,
                &mut ext_memo,
            )?;
            let form = finalize_output_form(aff, core.src_node)?;
            forms.push((eid, form));
        }
        let output = match forms.len() {
            1 => {
                let (output_node, form) = forms.pop().unwrap();
                LookaheadBqStageOutput::Single { output_node, form }
            }
            2 => {
                let (output_node_b, form_b) = forms.pop().unwrap();
                let (output_node_a, form_a) = forms.pop().unwrap();
                LookaheadBqStageOutput::Dual {
                    output_node_a,
                    form_a,
                    output_node_b,
                    form_b,
                }
            }
            _ => unreachable!(),
        };
        channels.push(LookaheadBqStageChannel {
            rec_group: core.rg_id,
            state_lanes: core.state_lanes,
            dead_output_lane: core.dead_output_lane,
            src_node: core.src_node,
            m: core.m,
            g: core.g,
            output,
        });
    }
    Some((channels, HashSet::new()))
}

/// Fuses minimal linear output reconstruction frontier from `post_nodes` (`stages[s_idx + 1]`)
/// directly into each lane of `LookaheadBq`.
///
/// Handles both:
/// - Full output chains (e.g. DF2T `y = b0 * x + z1(st[0])`, SVF `lp = st[1] + a2*st[0] + a3*(x - st[1])`,
///   DF-II `b0*st[0] + b1*st[1] + b2*z1(st[1])`)
/// - Multi-consumer / nonlinear follow-ups (e.g. cascaded 3-band EQ where `y1` feeds `b0_2*y1, b1_2*y1, b2_2*y1`,
///   or filter followed by `tanh(y)`): stops cleanly at the linear output frontier `y1` so `y1`
///   is fused while downstream consumers stay in `post_nodes`!
fn try_fuse_post_outputs(
    g: &SignalGraph,
    rates: &[Rate],
    delay_map: &HashMap<SigId, &DelayPlan>,
    cores: &[LaneCore],
    post_nodes: &[SigId],
    escaping_nodes: &HashSet<SigId>,
) -> Option<(Vec<LookaheadBqStageChannel>, HashSet<SigId>)> {
    let post_set: HashSet<SigId> = post_nodes.iter().copied().collect();
    let n_lanes = cores.len();

    // Compute per-node lane dependency mask in `post_nodes` (bit `l` => depends on lane `l`).
    let mut lane_mask: HashMap<SigId, u8> = HashMap::with_capacity(post_nodes.len());
    let mut direct_lane_reads: Vec<HashSet<SigId>> = vec![HashSet::new(); n_lanes];
    let mut post_consumers: HashMap<SigId, Vec<SigId>> = HashMap::new();

    for &sid in post_nodes {
        let mut mask = 0u8;
        for dep in direct_deps_local(g.node(sid)) {
            if post_set.contains(&dep) {
                post_consumers.entry(dep).or_default().push(sid);
                mask |= lane_mask.get(&dep).copied().unwrap_or(0);
            } else {
                for (l_idx, c) in cores.iter().enumerate() {
                    if c.lane_set.contains(&dep) {
                        mask |= 1u8 << l_idx;
                        direct_lane_reads[l_idx].insert(sid);
                    }
                }
            }
        }
        lane_mask.insert(sid, mask);
    }

    let mut all_consumed: HashSet<SigId> = HashSet::new();
    let mut channels: Vec<LookaheadBqStageChannel> = Vec::with_capacity(n_lanes);

    for (l_idx, core) in cores.iter().enumerate() {
        let bit = 1u8 << l_idx;
        if direct_lane_reads[l_idx].is_empty() {
            return None;
        }

        // Collect all nodes in `post_nodes` depending ONLY on this lane `l_idx`.
        let mut allowed: HashSet<SigId> = core.lane_set.clone();
        let mut dep_only: Vec<SigId> = Vec::new();
        for &sid in post_nodes {
            if lane_mask.get(&sid).copied().unwrap_or(0) == bit {
                allowed.insert(sid);
                dep_only.push(sid);
            }
        }
        let dep_only_set: HashSet<SigId> = dep_only.iter().copied().collect();

        // Extract affine forms for every node in `dep_only`.
        let mut memo = HashMap::new();
        let mut ext_memo = HashMap::new();
        let mut valid_affine: HashMap<SigId, LookaheadBqOutputForm> = HashMap::new();
        for &sid in &dep_only {
            if let Some(aff) = extract_affine2_stage(
                g,
                rates,
                delay_map,
                core.rg_id,
                core.state_lanes,
                sid,
                &allowed,
                &mut memo,
                &mut ext_memo,
            ) && let Some(form) = finalize_output_form(aff, core.src_node)
            {
                valid_affine.insert(sid, form);
            }
        }

        // Every direct reader of `core.lane_set` MUST be valid affine.
        if !direct_lane_reads[l_idx]
            .iter()
            .all(|sid| valid_affine.contains_key(sid))
        {
            return None;
        }

        // Build candidate frontier roots:
        // First try full escaping affine roots (e.g. final DF2T/SVF output);
        // otherwise compute the maximal affine frontier stopping before fan-out (>1 consumer),
        // cross-lane mixes, escaping nodes, or non-affine consumers!
        let mut frontier: Vec<SigId> = Vec::new();
        let mut frontier_consumed: HashSet<SigId> = HashSet::new();

        // Walk forward in topological `dep_only` order from `direct_lane_reads[l_idx]`:
        // A valid affine node `sid` stays internal (not a frontier stop) ONLY when:
        //  - it does NOT escape `post_nodes`,
        //  - it has >= 1 consumer in `post_nodes`,
        //  - ALL its consumers in `post_nodes` are in `valid_affine` (same lane, valid affine!),
        //  - AND either `sid` has a single consumer OR advancing still produces <= 2 frontier nodes.
        // We compute the tightest minimal frontier by stopping at any node that:
        //  1) escapes `post_nodes`, OR
        //  2) has any consumer outside `valid_affine`, OR
        //  3) has >= 2 consumers in `post_nodes` AND every consumer only uses `sid` (wait: e.g. `y1`
        //     feeding `b0_2*y1`, `b1_2*y1`, `b2_2*y1` has 3 consumers, so stopping at `y1` gives 1 root!).
        let mut reached: HashSet<SigId> = direct_lane_reads[l_idx].clone();
        for &sid in &dep_only {
            if !valid_affine.contains_key(&sid) {
                continue;
            }
            if !reached.contains(&sid) {
                // Check if any direct dep in `dep_only` is in `reached` and wasn't stopped.
                let from_reached = direct_deps_local(g.node(sid))
                    .iter()
                    .any(|d| frontier_consumed.contains(d) && !frontier.contains(d));
                if !from_reached {
                    continue;
                }
                reached.insert(sid);
            }
            frontier_consumed.insert(sid);
            let consumers = post_consumers.get(&sid);
            let escapes = escaping_nodes.contains(&sid);
            let all_consumers_affine = consumers
                .is_some_and(|cs| !cs.is_empty() && cs.iter().all(|c| valid_affine.contains_key(c)));
            let fanout_stop = consumers.is_some_and(|cs| {
                cs.len() > 1
                    && cs
                        .iter()
                        .any(|c| escaping_nodes.contains(c) || post_consumers.get(c).is_none_or(Vec::is_empty))
            });
            if escapes || !all_consumers_affine || fanout_stop {
                frontier.push(sid);
            }
        }

        // Verify soundness of `(frontier, frontier_consumed)`:
        // 1. 1 or 2 output roots.
        if frontier.is_empty() || frontier.len() > 2 {
            return None;
        }
        let frontier_set: HashSet<SigId> = frontier.iter().copied().collect();
        // 2. Every direct reader of `core.lane_set` must be in `frontier_consumed`, and NO
        //    unconsumed node in `post_nodes` may directly read `core.lane_set` or any interior
        //    node in `frontier_consumed \ frontier_set`.
        if !direct_lane_reads[l_idx]
            .iter()
            .all(|sid| frontier_consumed.contains(sid))
        {
            return None;
        }
        for &cid in &frontier_consumed {
            if !frontier_set.contains(&cid) && escaping_nodes.contains(&cid) {
                return None;
            }
        }
        for &sid in post_nodes {
            if frontier_consumed.contains(&sid) {
                continue;
            }
            for dep in direct_deps_local(g.node(sid)) {
                if core.lane_set.contains(&dep) {
                    return None;
                }
                if frontier_consumed.contains(&dep) && !frontier_set.contains(&dep) {
                    return None;
                }
            }
        }
        // 3. No overlap with another lane's consumed nodes (guaranteed by `lane_mask == bit`, double-check!).
        if frontier_consumed.iter().any(|sid| !dep_only_set.contains(sid) || all_consumed.contains(sid)) {
            return None;
        }

        all_consumed.extend(frontier_consumed);
        let output = match frontier.len() {
            1 => {
                let output_node = frontier[0];
                let form = valid_affine.remove(&output_node)?;
                LookaheadBqStageOutput::Single { output_node, form }
            }
            2 => {
                let output_node_a = frontier[0];
                let output_node_b = frontier[1];
                let form_a = valid_affine.remove(&output_node_a)?;
                let form_b = valid_affine.remove(&output_node_b)?;
                LookaheadBqStageOutput::Dual {
                    output_node_a,
                    form_a,
                    output_node_b,
                    form_b,
                }
            }
            _ => unreachable!(),
        };
        channels.push(LookaheadBqStageChannel {
            rec_group: core.rg_id,
            state_lanes: core.state_lanes,
            dead_output_lane: core.dead_output_lane,
            src_node: core.src_node,
            m: core.m.clone(),
            g: core.g.clone(),
            output,
        });
    }

    Some((channels, all_consumed))
}
