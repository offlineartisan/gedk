//! Automatic Lookahead-4 Hillis-Steele 1-Pole Linear IIR Detection (`FunctionalOptMode::FastMath`).
//!
//! Detects delay-free affine 1-pole recurrences `y[t] = a * y[t-1] + b * x[t]` with
//! block-rate (`Rate <= Block`) coefficients `a` and `b` — handling `si_smooth`
//! (`(1 - c) * x + c * prev`), `smooth3` (`x + c * (prev - x)`), and input-scaled
//! variants (`x = input[ch] * drive`).
//!
//! Lowers matched recurrences to a 4-wide Hillis-Steele FMA prefix scan (`mul_add`) with a
//! clean `len % 4` scalar tail (matching the formally proved `lookahead4_hs_equiv_scalar_q`
//! equivalence over ℚ, `< 1e-14` error vs strict scalar IEEE-754).

use std::collections::HashSet;

use super::{
    BinaryOp, DelayPlan, DelayStorage, MidiUsage, Rate, RecGroupId, SigId, SigNode, SignalGraph,
    UnaryOp,
};

/// Block-rate (`Rate <= Block`) scalar coefficient expression evaluated once per block.
#[derive(Debug, Clone, PartialEq)]
pub enum CoeffExpr {
    Const(f64),
    Node(SigId),
    Neg(Box<CoeffExpr>),
    Add(Box<CoeffExpr>, Box<CoeffExpr>),
    Sub(Box<CoeffExpr>, Box<CoeffExpr>),
    Mul(Box<CoeffExpr>, Box<CoeffExpr>),
}

impl CoeffExpr {
    pub(crate) fn is_zero(&self) -> bool {
        matches!(self, Self::Const(v) if v.to_bits() == 0.0_f64.to_bits())
    }

    pub(crate) fn is_one(&self) -> bool {
        matches!(self, Self::Const(v) if v.to_bits() == 1.0_f64.to_bits())
    }

    pub(crate) fn is_neg_one(&self) -> bool {
        matches!(self, Self::Const(v) if v.to_bits() == (-1.0_f64).to_bits())
    }

    pub(crate) fn simplify(self) -> Self {
        match self {
            Self::Neg(inner) => match inner.simplify() {
                Self::Const(v) => Self::Const(-v),
                Self::Neg(x) => *x,
                Self::Sub(a, b) => Self::Sub(b, a).simplify(),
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
                    (Self::Const(x), Self::Const(y)) => Self::Const(x + y),
                    (x, Self::Neg(y)) => Self::Sub(Box::new(x), y).simplify(),
                    (Self::Neg(x), y) => Self::Sub(Box::new(y), x).simplify(),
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
                    return Self::Const(0.0);
                }
                match (a, b) {
                    (Self::Const(x), Self::Const(y)) => Self::Const(x - y),
                    (x, Self::Neg(y)) => Self::Add(Box::new(x), y).simplify(),
                    (x, y) => Self::Sub(Box::new(x), Box::new(y)),
                }
            }
            Self::Mul(a, b) => {
                let a = a.simplify();
                let b = b.simplify();
                if a.is_zero() || b.is_zero() {
                    return Self::Const(0.0);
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
                    (Self::Const(x), Self::Const(y)) => Self::Const(x * y),
                    (Self::Neg(x), y) => Self::Neg(Box::new(Self::Mul(x, Box::new(y)).simplify())).simplify(),
                    (x, Self::Neg(y)) => Self::Neg(Box::new(Self::Mul(Box::new(x), y).simplify())).simplify(),
                    (x, y) => Self::Mul(Box::new(x), Box::new(y)),
                }
            }
            other => other,
        }
    }

    pub(crate) fn mul(self, other: Self) -> Self {
        Self::Mul(Box::new(self), Box::new(other)).simplify()
    }

    pub(crate) fn neg(self) -> Self {
        Self::Neg(Box::new(self)).simplify()
    }

    pub(crate) fn add(self, other: Self) -> Self {
        Self::Add(Box::new(self), Box::new(other)).simplify()
    }

    pub(crate) fn sub(self, other: Self) -> Self {
        Self::Sub(Box::new(self), Box::new(other)).simplify()
    }
}

/// One whole-block Lookahead-4 Hillis-Steele 1-pole recurrence channel:
/// `y[t] = a * y[t-1] + b * in[input_ch][t]`, writing `y[t]` (or `post_scale * y[t]`)
/// directly to `out[output_ch][t]`.
#[derive(Debug, Clone)]
pub struct Lookahead1pChannel {
    pub rec_group: RecGroupId,
    pub input_ch: usize,
    pub output_ch: usize,
    pub a_coeff: CoeffExpr,
    pub b_coeff: CoeffExpr,
    pub post_scale: Option<CoeffExpr>,
}

/// Whole-block Lookahead-4 Hillis-Steele plan for a pure 1-pole smoother graph.
#[derive(Debug, Clone)]
pub struct Lookahead1pPlan {
    pub k_factor: usize,
    pub channels: Vec<Lookahead1pChannel>,
}

/// One stage-level Lookahead-4 Hillis-Steele 1-pole channel inside `ChunkSchedule`:
/// `y[t] = a * y[t-1] + b * src[t]`, where `src` is an external sample-rate signal
/// (`Input`, `Midi`, or an earlier stage's scratch `SigId`) and `output_node` is `rg.next[0]`.
#[derive(Debug, Clone)]
pub struct Lookahead1pStageChannel {
    pub rec_group: RecGroupId,
    pub src_node: SigId,
    pub output_node: SigId,
    pub a_coeff: CoeffExpr,
    pub b_coeff: CoeffExpr,
}

#[derive(Debug, Clone)]
struct LinearForm<S: Copy + Eq> {
    a: Option<CoeffExpr>,
    src: Option<(S, CoeffExpr)>,
}

impl<S: Copy + Eq> LinearForm<S> {
    fn scale(self, factor: CoeffExpr) -> Self {
        Self {
            a: self.a.map(|c| c.mul(factor.clone())),
            src: self.src.map(|(s, c)| (s, c.mul(factor))),
        }
    }

    fn neg(self) -> Self {
        Self {
            a: self.a.map(CoeffExpr::neg),
            src: self.src.map(|(s, c)| (s, c.neg())),
        }
    }

    fn combine_add(self, rhs: Self) -> Option<Self> {
        let a = match (self.a, rhs.a) {
            (None, x) | (x, None) => x,
            (Some(c1), Some(c2)) => Some(c1.add(c2)),
        };
        let src = match (self.src, rhs.src) {
            (None, x) | (x, None) => x,
            (Some((s1, c1)), Some((s2, c2))) if s1 == s2 => Some((s1, c1.add(c2))),
            _ => return None,
        };
        Some(Self { a, src })
    }

    fn combine_sub(self, rhs: Self) -> Option<Self> {
        let a = match (self.a, rhs.a) {
            (x, None) => x,
            (None, Some(c2)) => Some(c2.neg()),
            (Some(c1), Some(c2)) => Some(c1.sub(c2)),
        };
        let src = match (self.src, rhs.src) {
            (x, None) => x,
            (None, Some((s2, c2))) => Some((s2, c2.neg())),
            (Some((s1, c1)), Some((s2, c2))) if s1 == s2 => Some((s1, c1.sub(c2))),
            _ => return None,
        };
        Some(Self { a, src })
    }
}

pub(crate) fn coeff_from_node(g: &SignalGraph, id: SigId) -> CoeffExpr {
    match g.node(id) {
        SigNode::Const(v) => CoeffExpr::Const(*v),
        _ => CoeffExpr::Node(id),
    }
}

/// Extracts exact affine form `a * prev + b * in[ch]` across the entire graph (whole-block plan).
fn extract_linear_1p_input(
    g: &SignalGraph,
    rates: &[Rate],
    rg: RecGroupId,
    id: SigId,
) -> Option<LinearForm<usize>> {
    if rates[id.0] <= Rate::Block {
        // Constant/block-rate additive bias is excluded from pure `y = a*y + b*x`.
        return None;
    }
    match g.node(id) {
        SigNode::RecPrev { group, lane } if *group == rg && *lane == 0 => Some(LinearForm {
            a: Some(CoeffExpr::Const(1.0)),
            src: None,
        }),
        SigNode::Input(ch) => Some(LinearForm {
            a: None,
            src: Some((*ch, CoeffExpr::Const(1.0))),
        }),
        SigNode::Unary(UnaryOp::Neg, x) => {
            extract_linear_1p_input(g, rates, rg, *x).map(LinearForm::neg)
        }
        SigNode::Binary(BinaryOp::Mul, x, y) => {
            if rates[x.0] <= Rate::Block {
                extract_linear_1p_input(g, rates, rg, *y).map(|f| f.scale(coeff_from_node(g, *x)))
            } else if rates[y.0] <= Rate::Block {
                extract_linear_1p_input(g, rates, rg, *x).map(|f| f.scale(coeff_from_node(g, *y)))
            } else {
                None
            }
        }
        SigNode::Binary(BinaryOp::Add, x, y) => {
            let lx = extract_linear_1p_input(g, rates, rg, *x)?;
            let ly = extract_linear_1p_input(g, rates, rg, *y)?;
            lx.combine_add(ly)
        }
        SigNode::Binary(BinaryOp::Sub, x, y) => {
            let lx = extract_linear_1p_input(g, rates, rg, *x)?;
            let ly = extract_linear_1p_input(g, rates, rg, *y)?;
            lx.combine_sub(ly)
        }
        _ => None,
    }
}

/// Extracts exact affine form `a * prev + b * ext_sig` bounded to nodes inside `stage_set`.
fn extract_linear_1p_stage(
    g: &SignalGraph,
    rates: &[Rate],
    rg: RecGroupId,
    id: SigId,
    stage_set: &HashSet<SigId>,
) -> Option<LinearForm<SigId>> {
    if rates[id.0] <= Rate::Block {
        return None;
    }
    if !stage_set.contains(&id) {
        return Some(LinearForm {
            a: None,
            src: Some((id, CoeffExpr::Const(1.0))),
        });
    }
    match g.node(id) {
        SigNode::RecPrev { group, lane } if *group == rg && *lane == 0 => Some(LinearForm {
            a: Some(CoeffExpr::Const(1.0)),
            src: None,
        }),
        SigNode::Unary(UnaryOp::Neg, x) => {
            extract_linear_1p_stage(g, rates, rg, *x, stage_set).map(LinearForm::neg)
        }
        SigNode::Binary(BinaryOp::Mul, x, y) => {
            if rates[x.0] <= Rate::Block {
                extract_linear_1p_stage(g, rates, rg, *y, stage_set)
                    .map(|f| f.scale(coeff_from_node(g, *x)))
            } else if rates[y.0] <= Rate::Block {
                extract_linear_1p_stage(g, rates, rg, *x, stage_set)
                    .map(|f| f.scale(coeff_from_node(g, *y)))
            } else {
                None
            }
        }
        SigNode::Binary(BinaryOp::Add, x, y) => {
            let lx = extract_linear_1p_stage(g, rates, rg, *x, stage_set)?;
            let ly = extract_linear_1p_stage(g, rates, rg, *y, stage_set)?;
            lx.combine_add(ly)
        }
        SigNode::Binary(BinaryOp::Sub, x, y) => {
            let lx = extract_linear_1p_stage(g, rates, rg, *x, stage_set)?;
            let ly = extract_linear_1p_stage(g, rates, rg, *y, stage_set)?;
            lx.combine_sub(ly)
        }
        _ => None,
    }
}

/// Unwraps optional block-rate post-scaling on an output node: `scale * inner` -> `(inner, Some(scale))`.
fn unwrap_post_scale(g: &SignalGraph, rates: &[Rate], id: SigId) -> (SigId, Option<CoeffExpr>) {
    if let SigNode::Binary(BinaryOp::Mul, a, b) = g.node(id) {
        if rates[a.0] <= Rate::Block {
            return (*b, Some(coeff_from_node(g, *a)));
        }
        if rates[b.0] <= Rate::Block {
            return (*a, Some(coeff_from_node(g, *b)));
        }
    }
    (id, None)
}

/// Detects pure whole-graph time-invariant 1-pole linear recurrences eligible for direct
/// whole-block Lookahead-4 Hillis-Steele FMA lowering (zero scratch copies, folds input gain).
pub fn plan_lookahead_1p(
    g: &SignalGraph,
    rates: &[Rate],
    delay_plans: &[DelayPlan],
    midi_usage: &MidiUsage,
) -> Option<Lookahead1pPlan> {
    if !g.taps.is_empty() || g.report.gain_reduction_db.is_some() || !midi_usage.is_empty() {
        return None;
    }
    if delay_plans
        .iter()
        .any(|dp| !matches!(dp.storage, DelayStorage::Zero))
    {
        return None;
    }
    if g.rec_groups.is_empty() || g.rec_groups.len() != g.outputs.len() {
        return None;
    }
    if !g.rec_groups.iter().all(|rg| rg.width == 1) {
        return None;
    }

    let mut used_rgs = HashSet::new();
    let mut channels = Vec::with_capacity(g.outputs.len());

    for (out_ch, &out_id) in g.outputs.iter().enumerate() {
        let (core_id, post_scale) = unwrap_post_scale(g, rates, out_id);
        let rg = g.rec_groups.iter().find(|rg| rg.next[0] == core_id)?;
        if !used_rgs.insert(rg.id) {
            return None;
        }
        let form = extract_linear_1p_input(g, rates, rg.id, rg.next[0])?;
        let a_coeff = form.a?;
        let (input_ch, b_coeff) = form.src?;
        channels.push(Lookahead1pChannel {
            rec_group: rg.id,
            input_ch,
            output_ch: out_ch,
            a_coeff,
            b_coeff,
            post_scale,
        });
    }

    Some(Lookahead1pPlan {
        k_factor: 4,
        channels,
    })
}

/// Attempts to match a single recursive SCC (or 1..=2 lane `SoaLanes`) stage inside
/// `ChunkSchedule` as delay-free 1-pole linear recurrence channel(s) for Lookahead-4
/// Hillis-Steele lowering.
///
/// Only succeeds when every escaping node of the stage is one of the `rg.next[0]` outputs
/// (so `RecPrev` or internal temporaries are never missed by downstream stages).
pub fn try_match_stage_lookahead_1p(
    g: &SignalGraph,
    rates: &[Rate],
    delay_plans: &[DelayPlan],
    stage_nodes: &[SigId],
    rec_groups: &[RecGroupId],
    escaping_nodes: &HashSet<SigId>,
) -> Option<Vec<Lookahead1pStageChannel>> {
    if rec_groups.is_empty() || rec_groups.len() > 2 {
        return None;
    }
    let stage_set: HashSet<SigId> = stage_nodes.iter().copied().collect();
    // Reject if any non-zero delay belongs to this stage.
    for dp in delay_plans {
        if stage_set.contains(&dp.node) && !matches!(dp.storage, DelayStorage::Zero) {
            return None;
        }
    }

    let mut next_set: HashSet<SigId> = HashSet::with_capacity(rec_groups.len());
    for &rg_id in rec_groups {
        let rg = &g.rec_groups[rg_id.0];
        if rg.width != 1 {
            return None;
        }
        next_set.insert(rg.next[0]);
    }
    // Every node in this stage that escapes to downstream stages/outputs/taps MUST be `rg.next[0]`.
    for &sid in stage_nodes {
        if escaping_nodes.contains(&sid) && !next_set.contains(&sid) {
            return None;
        }
    }

    let mut channels = Vec::with_capacity(rec_groups.len());
    for &rg_id in rec_groups {
        let out_id = g.rec_groups[rg_id.0].next[0];
        let form = extract_linear_1p_stage(g, rates, rg_id, out_id, &stage_set)?;
        let a_coeff = form.a?;
        let (src_node, b_coeff) = form.src?;
        channels.push(Lookahead1pStageChannel {
            rec_group: rg_id,
            src_node,
            output_node: out_id,
            a_coeff,
            b_coeff,
        });
    }
    Some(channels)
}
