//! Cousot-Cousot Fixed-Point Interval Analysis with Finite Threshold Widening,
//! Mandatory Post-Fixpoint Soundness Verification (`F(X) ⊆ X`), Contraction Narrowing,
//! Affine Contraction Acceleration, Correlated Convex `Lerp` Recognition, and
//! Branch-Sensitive `Select` Refinement.
//!
//! Runs directly on `SignalGraph` IR for both nominal (`sliders_unbounded = false`,
//! used for inferring `maxSamples`) and worst-case raw-`set_param` (`sliders_unbounded = true`,
//! used for sound saturation / bounds-check elision in `plan_delays`, `plan_tables`, `plan_taps`).

use crate::ir::Program;

use super::{BinaryOp, Interval, MathFn1, MathFn2, SigId, SigNode, SignalGraph, UnaryOp};

/// Extended abstract interval domain with explicit bottom (`⊥`), separate NaN tracking,
/// half-bound preservation (`min = -Inf` or `max = +Inf`), and `raw_param_dependent` taint
/// for sound Cousot-Cousot Kleene iteration over IEEE-754 `binary64`.
///
/// Invariant for any non-bottom value (`!is_bottom`):
/// - `!min.is_nan() && !max.is_nan() && min <= max`
/// - `may_be_non_finite == !(min.is_finite() && max.is_finite())`
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct FixInterval {
    pub min: f64,
    pub max: f64,
    pub is_bottom: bool,
    pub may_be_non_finite: bool,
    pub may_be_nan: bool,
    pub raw_param_dependent: bool,
}

const THRESHOLDS: [f64; 18] = [
    0.0, 0.25, 0.5, 1.0, 2.0, 4.0, 8.0, 16.0, 32.0, 64.0, 128.0, 255.0, 256.0, 512.0, 1024.0,
    4096.0, 65536.0, 2_097_152.0,
];

impl FixInterval {
    pub const fn bottom() -> Self {
        Self {
            min: f64::INFINITY,
            max: f64::NEG_INFINITY,
            is_bottom: true,
            may_be_non_finite: false,
            may_be_nan: false,
            raw_param_dependent: false,
        }
    }

    pub fn constant(v: f64) -> Self {
        if v.is_finite() {
            Self {
                min: v,
                max: v,
                is_bottom: false,
                may_be_non_finite: false,
                may_be_nan: false,
                raw_param_dependent: false,
            }
        } else {
            Self {
                min: f64::NEG_INFINITY,
                max: f64::INFINITY,
                is_bottom: false,
                may_be_non_finite: true,
                may_be_nan: v.is_nan(),
                raw_param_dependent: false,
            }
        }
    }

    pub fn bounded(lo: f64, hi: f64, raw_param_dependent: bool) -> Self {
        if lo.is_finite() && hi.is_finite() && lo <= hi {
            Self {
                min: lo,
                max: hi,
                is_bottom: false,
                may_be_non_finite: false,
                may_be_nan: false,
                raw_param_dependent,
            }
        } else {
            Self::unbounded(true, raw_param_dependent)
        }
    }

    pub fn half_or_bounded(
        lo: f64,
        hi: f64,
        may_be_nan: bool,
        raw_param_dependent: bool,
    ) -> Self {
        if lo.is_nan() || hi.is_nan() || lo > hi {
            return Self::unbounded(true, raw_param_dependent);
        }
        let non_finite = !lo.is_finite() || !hi.is_finite();
        Self {
            min: lo,
            max: hi,
            is_bottom: false,
            may_be_non_finite: non_finite,
            may_be_nan,
            raw_param_dependent,
        }
    }

    pub const fn unbounded(may_be_nan: bool, raw_param_dependent: bool) -> Self {
        Self {
            min: f64::NEG_INFINITY,
            max: f64::INFINITY,
            is_bottom: false,
            may_be_non_finite: true,
            may_be_nan,
            raw_param_dependent,
        }
    }

    pub fn with_raw(mut self, raw: bool) -> Self {
        if !self.is_bottom {
            self.raw_param_dependent = self.raw_param_dependent || raw;
        }
        self
    }

    pub fn is_finite_bounded(&self) -> bool {
        !self.is_bottom
            && !self.may_be_non_finite
            && !self.may_be_nan
            && self.min.is_finite()
            && self.max.is_finite()
            && self.min <= self.max
    }

    pub fn subseteq(&self, other: &Self) -> bool {
        if self.is_bottom {
            return true;
        }
        if other.is_bottom {
            return false;
        }
        if self.raw_param_dependent && !other.raw_param_dependent {
            return false;
        }
        if self.may_be_nan && !other.may_be_nan {
            return false;
        }
        if self.may_be_non_finite && !other.may_be_non_finite {
            return false;
        }
        other.min <= self.min && self.max <= other.max
    }

    pub fn join(&self, other: &Self) -> Self {
        if self.is_bottom {
            return *other;
        }
        if other.is_bottom {
            return *self;
        }
        let lo = self.min.min(other.min);
        let hi = self.max.max(other.max);
        let non_finite =
            self.may_be_non_finite || other.may_be_non_finite || !lo.is_finite() || !hi.is_finite();
        Self {
            min: lo,
            max: hi,
            is_bottom: false,
            may_be_non_finite: non_finite,
            may_be_nan: self.may_be_nan || other.may_be_nan,
            raw_param_dependent: self.raw_param_dependent || other.raw_param_dependent,
        }
    }

    pub fn meet(&self, other: &Self) -> Self {
        if self.is_bottom || other.is_bottom {
            return Self::bottom();
        }
        let lo = self.min.max(other.min);
        let hi = self.max.min(other.max);
        let nan = self.may_be_nan && other.may_be_nan;
        let raw = self.raw_param_dependent || other.raw_param_dependent;
        if lo <= hi {
            Self::half_or_bounded(lo, hi, nan, raw)
        } else if nan {
            Self::unbounded(true, raw)
        } else {
            Self::bottom()
        }
    }

    /// Finite threshold widening `self ∇_T next` ensuring termination of ascending iteration.
    pub fn widen_thresholds(&self, next: &Self) -> Self {
        if self.is_bottom {
            return *next;
        }
        if next.is_bottom {
            return *self;
        }
        let raw = self.raw_param_dependent || next.raw_param_dependent;
        let nan = self.may_be_nan || next.may_be_nan;
        if !self.is_finite_bounded() || !next.is_finite_bounded() {
            if next.subseteq(self) {
                return *self;
            }
            return Self::unbounded(nan, raw);
        }
        let lo = if next.min < self.min {
            let mut chosen = f64::NEG_INFINITY;
            for &t in &THRESHOLDS {
                if -t <= next.min {
                    chosen = -t;
                    break;
                }
            }
            chosen
        } else {
            self.min
        };
        let hi = if next.max > self.max {
            let mut chosen = f64::INFINITY;
            for &t in &THRESHOLDS {
                if t >= next.max {
                    chosen = t;
                    break;
                }
            }
            chosen
        } else {
            self.max
        };
        if lo.is_finite() && hi.is_finite() && lo <= hi {
            Self::bounded(lo, hi, raw)
        } else {
            Self::unbounded(nan, raw)
        }
    }

    pub fn to_interval(self) -> Interval {
        if self.is_bottom {
            return Interval::unbounded(self.raw_param_dependent);
        }
        if self.is_finite_bounded() {
            Interval {
                min: self.min,
                max: self.max,
                may_be_non_finite: false,
                raw_param_dependent: self.raw_param_dependent,
            }
        } else {
            Interval {
                min: self.min,
                max: self.max,
                may_be_non_finite: true,
                raw_param_dependent: self.raw_param_dependent,
            }
        }
    }
}

/// Output of the Cousot-Cousot fixed-point interval analysis pass.
#[derive(Debug, Clone)]
pub struct FixpointResult {
    pub intervals: Vec<FixInterval>,
    pub rec_intervals: Vec<Vec<FixInterval>>,
    pub ascending_iters: usize,
    pub narrowing_iters: usize,
    pub verified_post_fixpoint: bool,
    pub bounded_rec_lanes: usize,
    pub total_rec_lanes: usize,
}

#[inline]
fn next_down_safe(x: f64) -> f64 {
    if !x.is_finite() {
        return x;
    }
    if x == 0.0 {
        return -f64::MIN_POSITIVE;
    }
    let y = x.next_down();
    if y.is_finite() { y } else { x }
}

#[inline]
fn next_up_safe(x: f64) -> f64 {
    if !x.is_finite() {
        return x;
    }
    if x == 0.0 {
        return f64::MIN_POSITIVE;
    }
    let y = x.next_up();
    if y.is_finite() { y } else { x }
}

#[inline]
fn is_exact_int_within(x: f64, limit: f64) -> bool {
    x.is_finite() && x.fract() == 0.0 && x.abs() <= limit
}

#[inline]
fn exact_add_sub_endpoint(a: f64, b: f64, res: f64) -> bool {
    const LIM: f64 = (1u64 << 52) as f64;
    is_exact_int_within(a, LIM) && is_exact_int_within(b, LIM) && is_exact_int_within(res, LIM)
}

#[inline]
fn exact_mul_endpoint(a: f64, b: f64, res: f64) -> bool {
    const LIM: f64 = (1u64 << 26) as f64;
    is_exact_int_within(a, LIM)
        && is_exact_int_within(b, LIM)
        && is_exact_int_within(res, (1u64 << 52) as f64)
}

#[inline]
fn round_down_op(exact: bool, x: f64) -> f64 {
    if exact { x } else { next_down_safe(x) }
}

#[inline]
fn round_up_op(exact: bool, x: f64) -> f64 {
    if exact { x } else { next_up_safe(x) }
}

/// Directed-rounding enclosure for transcendental / correlated expressions where libm or
/// algebraic reassociation can differ by <= 1 ULP.
#[inline]
fn enclose(lo: f64, hi: f64, raw: bool) -> FixInterval {
    if !lo.is_finite() || !hi.is_finite() || lo > hi {
        return FixInterval::unbounded(true, raw);
    }
    let lo_e = if lo.fract() == 0.0 && lo.abs() <= (1u64 << 52) as f64 {
        lo
    } else {
        next_down_safe(lo)
    };
    let hi_e = if hi.fract() == 0.0 && hi.abs() <= (1u64 << 52) as f64 {
        hi
    } else {
        next_up_safe(hi)
    };
    FixInterval::bounded(lo_e, hi_e, raw)
}

#[inline]
fn restrict_to_range(iv: FixInterval, lo: f64, hi: f64, raw: bool) -> FixInterval {
    if iv.is_bottom {
        return FixInterval::bottom();
    }
    let nlo = iv.min.max(lo);
    let nhi = iv.max.min(hi);
    if nlo <= nhi && nlo.is_finite() && nhi.is_finite() {
        FixInterval::bounded(nlo, nhi, iv.raw_param_dependent || raw)
    } else {
        FixInterval::bottom()
    }
}

fn eval_add_exact(ia: FixInterval, ib: FixInterval) -> FixInterval {
    if ia.is_bottom || ib.is_bottom {
        return FixInterval::bottom();
    }
    let raw = ia.raw_param_dependent || ib.raw_param_dependent;
    if ia.is_finite_bounded() && ib.is_finite_bounded() {
        let lo = ia.min + ib.min;
        let hi = ia.max + ib.max;
        if lo.is_finite() && hi.is_finite() {
            let lo_e = round_down_op(exact_add_sub_endpoint(ia.min, ib.min, lo), lo);
            let hi_e = round_up_op(exact_add_sub_endpoint(ia.max, ib.max, hi), hi);
            FixInterval::bounded(lo_e, hi_e, raw)
        } else {
            FixInterval::unbounded(false, raw)
        }
    } else if !ia.may_be_nan && !ib.may_be_nan && ia.min.is_finite() && ib.min.is_finite() {
        let lo = ia.min + ib.min;
        if lo.is_finite() {
            let lo_e = round_down_op(exact_add_sub_endpoint(ia.min, ib.min, lo), lo);
            FixInterval::half_or_bounded(lo_e, f64::INFINITY, false, raw)
        } else {
            FixInterval::unbounded(false, raw)
        }
    } else if !ia.may_be_nan && !ib.may_be_nan && ia.max.is_finite() && ib.max.is_finite() {
        let hi = ia.max + ib.max;
        if hi.is_finite() {
            let hi_e = round_up_op(exact_add_sub_endpoint(ia.max, ib.max, hi), hi);
            FixInterval::half_or_bounded(f64::NEG_INFINITY, hi_e, false, raw)
        } else {
            FixInterval::unbounded(false, raw)
        }
    } else {
        FixInterval::unbounded(true, raw)
    }
}

fn eval_sub_exact(ia: FixInterval, ib: FixInterval) -> FixInterval {
    if ia.is_bottom || ib.is_bottom {
        return FixInterval::bottom();
    }
    let raw = ia.raw_param_dependent || ib.raw_param_dependent;
    if ia.is_finite_bounded() && ib.is_finite_bounded() {
        let lo = ia.min - ib.max;
        let hi = ia.max - ib.min;
        if lo.is_finite() && hi.is_finite() {
            let lo_e = round_down_op(exact_add_sub_endpoint(ia.min, ib.max, lo), lo);
            let hi_e = round_up_op(exact_add_sub_endpoint(ia.max, ib.min, hi), hi);
            FixInterval::bounded(lo_e, hi_e, raw)
        } else {
            FixInterval::unbounded(false, raw)
        }
    } else {
        FixInterval::unbounded(true, raw)
    }
}

fn eval_mul_exact(ia: FixInterval, ib: FixInterval) -> FixInterval {
    if ia.is_bottom || ib.is_bottom {
        return FixInterval::bottom();
    }
    let raw = ia.raw_param_dependent || ib.raw_param_dependent;
    if ia.is_finite_bounded() && ib.is_finite_bounded() {
        let corners = [
            (ia.min, ib.min),
            (ia.min, ib.max),
            (ia.max, ib.min),
            (ia.max, ib.max),
        ];
        let mut lo = f64::INFINITY;
        let mut hi = f64::NEG_INFINITY;
        for (a, b) in corners {
            let p = a * b;
            let ex = exact_mul_endpoint(a, b, p);
            lo = lo.min(round_down_op(ex, p));
            hi = hi.max(round_up_op(ex, p));
        }
        if lo.is_finite() && hi.is_finite() {
            FixInterval::bounded(lo, hi, raw)
        } else {
            FixInterval::unbounded(false, raw)
        }
    } else if !ia.may_be_nan
        && !ib.may_be_nan
        && ((ia.min > 0.0 && ia.max.is_finite() && ib.min >= 0.0)
            || (ib.min > 0.0 && ib.max.is_finite() && ia.min >= 0.0)
            || (ia.min > 0.0 && ib.min > 0.0))
    {
        let lo = ia.min * ib.min;
        let lo_e = if lo.is_finite() {
            round_down_op(exact_mul_endpoint(ia.min, ib.min, lo), lo).max(0.0)
        } else {
            0.0
        };
        FixInterval::half_or_bounded(lo_e, f64::INFINITY, false, raw)
    } else {
        FixInterval::unbounded(
            ia.may_be_nan || ib.may_be_nan || ia.may_be_non_finite || ib.may_be_non_finite,
            raw,
        )
    }
}

#[inline]
fn exact_div_endpoint(a: f64, b: f64, q: f64) -> bool {
    exact_mul_endpoint(q, b, a)
}

fn eval_div_exact(ia: FixInterval, ib: FixInterval) -> FixInterval {
    if ia.is_bottom || ib.is_bottom {
        return FixInterval::bottom();
    }
    let raw = ia.raw_param_dependent || ib.raw_param_dependent;
    if ia.is_finite_bounded() && ib.is_finite_bounded() {
        if ib.min > 0.0 || ib.max < 0.0 {
            let corners = [
                (ia.min, ib.min),
                (ia.min, ib.max),
                (ia.max, ib.min),
                (ia.max, ib.max),
            ];
            let mut lo = f64::INFINITY;
            let mut hi = f64::NEG_INFINITY;
            for (a, b) in corners {
                let q = a / b;
                let ex = exact_div_endpoint(a, b, q);
                lo = lo.min(round_down_op(ex, q));
                hi = hi.max(round_up_op(ex, q));
            }
            if lo.is_finite() && hi.is_finite() {
                FixInterval::bounded(lo, hi, raw)
            } else {
                FixInterval::unbounded(false, raw)
            }
        } else {
            // `gedk_div` returns `0.0` at `b == 0.0`, but near 0 can be arbitrarily large.
            FixInterval::unbounded(false, raw)
        }
    } else {
        FixInterval::unbounded(
            ia.may_be_nan || ib.may_be_nan || ia.may_be_non_finite,
            raw,
        )
    }
}

/// Correlated convex-combination transfer for `a + t * (b - a)` (`smooth3`),
/// `b + (1 - t) * (a - b)` (`smooth`), or `(1 - t) * a + t * b` (`si_smooth`).
fn eval_lerp(ia: FixInterval, ib: FixInterval, it: FixInterval) -> FixInterval {
    if ia.is_bottom || ib.is_bottom || it.is_bottom {
        return FixInterval::bottom();
    }
    let raw = ia.raw_param_dependent || ib.raw_param_dependent || it.raw_param_dependent;
    if ia.is_finite_bounded() && ib.is_finite_bounded() && it.is_finite_bounded() {
        let av = [ia.min, ia.max];
        let bv = [ib.min, ib.max];
        let tv = [it.min, it.max];
        let mut lo = f64::INFINITY;
        let mut hi = f64::NEG_INFINITY;
        for &a in &av {
            for &b in &bv {
                for &t in &tv {
                    // Bilinear function achieves its extrema on the 8 box vertices.
                    let v = (1.0 - t) * a + t * b;
                    if !v.is_finite() {
                        return FixInterval::unbounded(true, raw);
                    }
                    lo = lo.min(v);
                    hi = hi.max(v);
                }
            }
        }
        // Account for up to 2 ULPs of rounding difference across smooth3/smooth/si_smooth.
        let lo_e = next_down_safe(next_down_safe(lo));
        let hi_e = next_up_safe(next_up_safe(hi));
        FixInterval::bounded(lo_e, hi_e, raw)
    } else {
        FixInterval::unbounded(true, raw)
    }
}

/// Detect `a + t * (b - a)` or `b + (1 - t) * (a - b)` or `(1 - t) * a + t * b`.
fn match_lerp(graph: &SignalGraph, id: SigId) -> Option<(SigId, SigId, SigId)> {
    let SigNode::Binary(BinaryOp::Add, lhs, rhs) = graph.node(id) else {
        return None;
    };
    // Try both operand orders for `base + mul`.
    for (base, mul_id) in [(*lhs, *rhs), (*rhs, *lhs)] {
        if let SigNode::Binary(BinaryOp::Mul, m1, m2) = graph.node(mul_id) {
            for (t, diff_id) in [(*m1, *m2), (*m2, *m1)] {
                if let SigNode::Binary(BinaryOp::Sub, d1, d2) = graph.node(diff_id)
                    && *d2 == base
                {
                    // `base + t * (d1 - base)` => lerp(base, d1, t)
                    return Some((base, *d1, t));
                }
            }
        }
    }
    // Check `(1 - t) * a + t * b` (either operand order).
    if let (SigNode::Binary(BinaryOp::Mul, l1, l2), SigNode::Binary(BinaryOp::Mul, r1, r2)) =
        (graph.node(*lhs), graph.node(*rhs))
    {
        for (la, lb) in [(*l1, *l2), (*l2, *l1)] {
            if let SigNode::Binary(BinaryOp::Sub, one, t_cand) = graph.node(la)
                && matches!(graph.node(*one), SigNode::Const(c) if c.to_bits() == 1.0_f64.to_bits())
            {
                if *r1 == *t_cand {
                    return Some((lb, *r2, *t_cand));
                }
                if *r2 == *t_cand {
                    return Some((lb, *r1, *t_cand));
                }
            }
        }
        for (ra, rb) in [(*r1, *r2), (*r2, *r1)] {
            if let SigNode::Binary(BinaryOp::Sub, one, t_cand) = graph.node(ra)
                && matches!(graph.node(*one), SigNode::Const(c) if c.to_bits() == 1.0_f64.to_bits())
            {
                if *l1 == *t_cand {
                    return Some((rb, *l2, *t_cand));
                }
                if *l2 == *t_cand {
                    return Some((rb, *l1, *t_cand));
                }
            }
        }
    }
    None
}

/// Evaluate `Math.min` / `Math.max` soundly under IEEE-754 `f64::min`/`f64::max`
/// (and JSFX `__fn_min`/`__fn_max`) semantics, where a non-NaN operand always suppresses NaN
/// and preserves half-bounds so `Math.min(Math.max(x, lo), hi)` proves `[lo, hi]`.
fn eval_min_max(ia: FixInterval, ib: FixInterval, is_max: bool) -> FixInterval {
    if ia.is_bottom || ib.is_bottom {
        return FixInterval::bottom();
    }
    let raw = ia.raw_param_dependent || ib.raw_param_dependent;
    let na = ia.may_be_nan;
    let nb = ib.may_be_nan;
    if is_max {
        match (na, nb) {
            (false, false) => {
                FixInterval::half_or_bounded(ia.min.max(ib.min), ia.max.max(ib.max), false, raw)
            }
            (true, false) => {
                FixInterval::half_or_bounded(ib.min, ia.max.max(ib.max), false, raw)
            }
            (false, true) => {
                FixInterval::half_or_bounded(ia.min, ia.max.max(ib.max), false, raw)
            }
            (true, true) => FixInterval::unbounded(true, raw),
        }
    } else {
        match (na, nb) {
            (false, false) => {
                FixInterval::half_or_bounded(ia.min.min(ib.min), ia.max.min(ib.max), false, raw)
            }
            (true, false) => {
                FixInterval::half_or_bounded(ia.min.min(ib.min), ib.max, false, raw)
            }
            (false, true) => {
                FixInterval::half_or_bounded(ia.min.min(ib.min), ia.max, false, raw)
            }
            (true, true) => FixInterval::unbounded(true, raw),
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn eval_branch(
    graph: &SignalGraph,
    program: &Program,
    id: SigId,
    ivs: &[FixInterval],
    rec_ivs: &[Vec<FixInterval>],
    overrides: &[(SigId, FixInterval)],
    sliders_unbounded: bool,
    depth: u32,
) -> FixInterval {
    for &(oid, oiv) in overrides {
        if oid == id {
            return oiv;
        }
    }
    if depth == 0 {
        return ivs[id.0];
    }
    eval_node(
        graph,
        program,
        id,
        ivs,
        rec_ivs,
        overrides,
        sliders_unbounded,
        depth - 1,
    )
}

#[allow(clippy::too_many_arguments)]
fn eval_node(
    graph: &SignalGraph,
    program: &Program,
    id: SigId,
    ivs: &[FixInterval],
    rec_ivs: &[Vec<FixInterval>],
    overrides: &[(SigId, FixInterval)],
    sliders_unbounded: bool,
    branch_depth: u32,
) -> FixInterval {
    let get = |sid: SigId| -> FixInterval {
        for &(oid, oiv) in overrides {
            if oid == sid {
                return oiv;
            }
        }
        if !overrides.is_empty() && branch_depth > 0 {
            eval_branch(
                graph,
                program,
                sid,
                ivs,
                rec_ivs,
                overrides,
                sliders_unbounded,
                branch_depth,
            )
        } else {
            ivs[sid.0]
        }
    };

    // Correlated convex-combination check for 1-pole smoothers (`smooth3`, `smooth`, `si_smooth`).
    // Intersect (`meet`) with uncorrelated exact evaluation so constant-`t` blends remain exact
    // while variable-`t` blends avoid interval dependency blowup.
    let lerp_bound = if let Some((a, b, t)) = match_lerp(graph, id) {
        let ia = get(a);
        let ib = get(b);
        let it = get(t);
        if ia.is_finite_bounded() && ib.is_finite_bounded() && it.is_finite_bounded() {
            Some(eval_lerp(ia, ib, it))
        } else {
            None
        }
    } else {
        None
    };

    let base_iv = match graph.node(id) {
        SigNode::Const(v) => FixInterval::constant(*v),
        SigNode::Input(_) => FixInterval::unbounded(true, false),
        SigNode::Host(_) => FixInterval::unbounded(true, false),
        SigNode::Slider(idx) => {
            if sliders_unbounded {
                // Worst-case raw `set_param`: arbitrary f64 including NaN / ±Inf.
                // `raw_param_dependent` stays `false` because the unbounded value itself already
                // forces any unclamped consumer to stay unbounded; only constant-clamped
                // expressions can regain a finite bound, which then holds for ALL raw inputs.
                FixInterval::unbounded(true, false)
            } else if let Some(s) = program.sliders.get(*idx) {
                let lo = s.min_across_configs.min(s.max_across_configs);
                let hi = s.min_across_configs.max(s.max_across_configs);
                FixInterval::bounded(lo, hi, true)
            } else {
                FixInterval::unbounded(true, true)
            }
        }
        SigNode::Midi(m) => {
            let iv = m.interval();
            if iv.is_finite_bounded() {
                FixInterval::bounded(iv.min, iv.max, false)
            } else {
                FixInterval::unbounded(true, false)
            }
        }
        SigNode::TableIndex(t) => {
            let max_idx = graph
                .tables
                .get(*t)
                .map(|tb| tb.size.saturating_sub(1) as f64)
                .unwrap_or(0.0);
            FixInterval::bounded(0.0, max_idx, false)
        }
        SigNode::RecPrev { group, lane } => rec_ivs[group.0][*lane],
        SigNode::Unary(op, a) => {
            let ia = get(*a);
            if ia.is_bottom {
                return FixInterval::bottom();
            }
            match op {
                UnaryOp::Neg => {
                    if ia.is_finite_bounded() {
                        FixInterval::bounded(-ia.max, -ia.min, ia.raw_param_dependent)
                    } else {
                        FixInterval::half_or_bounded(
                            -ia.max,
                            -ia.min,
                            ia.may_be_nan,
                            ia.raw_param_dependent,
                        )
                    }
                }
                UnaryOp::Not => FixInterval::bounded(0.0, 1.0, false),
                UnaryOp::BitNot => FixInterval::unbounded(false, ia.raw_param_dependent),
            }
        }
        SigNode::Binary(op, a, b) => {
            let ia = get(*a);
            let ib = get(*b);
            if ia.is_bottom || ib.is_bottom {
                return FixInterval::bottom();
            }
            let raw = ia.raw_param_dependent || ib.raw_param_dependent;
            match op {
                BinaryOp::Eq
                | BinaryOp::Ne
                | BinaryOp::Lt
                | BinaryOp::Le
                | BinaryOp::Gt
                | BinaryOp::Ge => FixInterval::bounded(0.0, 1.0, false),
                BinaryOp::Add => eval_add_exact(ia, ib),
                BinaryOp::Sub => eval_sub_exact(ia, ib),
                BinaryOp::Mul => {
                    if a == b {
                        if ia.is_finite_bounded() {
                            let lo = if ia.min <= 0.0 && ia.max >= 0.0 {
                                0.0
                            } else {
                                (ia.min * ia.min).min(ia.max * ia.max)
                            };
                            let hi = (ia.min * ia.min).max(ia.max * ia.max);
                            if lo.is_finite() && hi.is_finite() {
                                enclose(lo, hi, raw)
                            } else {
                                FixInterval::half_or_bounded(
                                    if lo.is_finite() { lo } else { 0.0 },
                                    f64::INFINITY,
                                    false,
                                    raw,
                                )
                            }
                        } else if !ia.may_be_nan {
                            FixInterval::half_or_bounded(0.0, f64::INFINITY, false, raw)
                        } else {
                            FixInterval::unbounded(true, raw)
                        }
                    } else {
                        eval_mul_exact(ia, ib)
                    }
                }
                BinaryOp::Div => eval_div_exact(ia, ib),
                BinaryOp::Mod => {
                    if ia.is_finite_bounded() && ib.is_finite_bounded() {
                        let bmax = ib.min.abs().max(ib.max.abs());
                        if bmax.is_finite() {
                            let lo = if ia.min < 0.0 { -bmax } else { 0.0 };
                            let hi = if ia.max > 0.0 { bmax } else { 0.0 };
                            enclose(lo, hi, raw)
                        } else {
                            FixInterval::unbounded(true, raw)
                        }
                    } else {
                        FixInterval::unbounded(true, raw)
                    }
                }
                _ => FixInterval::unbounded(true, raw),
            }
        }
        SigNode::Math1(f, a) => {
            let ia = get(*a);
            if ia.is_bottom {
                return FixInterval::bottom();
            }
            let raw = ia.raw_param_dependent;
            match f {
                MathFn1::Sin | MathFn1::Cos => {
                    if ia.is_finite_bounded() {
                        FixInterval::bounded(-1.0, 1.0, raw)
                    } else {
                        FixInterval::unbounded(true, raw)
                    }
                }
                MathFn1::Abs => {
                    if ia.is_finite_bounded() {
                        let lo = if ia.min <= 0.0 && ia.max >= 0.0 {
                            0.0
                        } else {
                            ia.min.abs().min(ia.max.abs())
                        };
                        FixInterval::bounded(lo, ia.min.abs().max(ia.max.abs()), raw)
                    } else if !ia.may_be_nan {
                        FixInterval::half_or_bounded(0.0, f64::INFINITY, false, raw)
                    } else {
                        FixInterval::unbounded(true, raw)
                    }
                }
                MathFn1::Floor => {
                    if ia.is_finite_bounded() {
                        FixInterval::bounded(ia.min.floor(), ia.max.floor(), raw)
                    } else {
                        FixInterval::unbounded(ia.may_be_nan, raw)
                    }
                }
                MathFn1::Ceil => {
                    if ia.is_finite_bounded() {
                        FixInterval::bounded(ia.min.ceil(), ia.max.ceil(), raw)
                    } else {
                        FixInterval::unbounded(ia.may_be_nan, raw)
                    }
                }
                MathFn1::Round => {
                    if ia.is_finite_bounded() {
                        FixInterval::bounded(ia.min.round(), ia.max.round(), raw)
                    } else {
                        FixInterval::unbounded(ia.may_be_nan, raw)
                    }
                }
                MathFn1::Trunc => {
                    if ia.is_finite_bounded() {
                        FixInterval::bounded(ia.min.trunc(), ia.max.trunc(), raw)
                    } else {
                        FixInterval::unbounded(ia.may_be_nan, raw)
                    }
                }
                MathFn1::Sign => FixInterval::bounded(-1.0, 1.0, false),
                MathFn1::Sqr => {
                    if ia.is_finite_bounded() {
                        let lo = if ia.min <= 0.0 && ia.max >= 0.0 {
                            0.0
                        } else {
                            (ia.min * ia.min).min(ia.max * ia.max)
                        };
                        let hi = (ia.min * ia.min).max(ia.max * ia.max);
                        if lo.is_finite() && hi.is_finite() {
                            FixInterval::bounded(lo, hi, raw)
                        } else {
                            FixInterval::half_or_bounded(
                                if lo.is_finite() { lo } else { 0.0 },
                                f64::INFINITY,
                                false,
                                raw,
                            )
                        }
                    } else if !ia.may_be_nan {
                        FixInterval::half_or_bounded(0.0, f64::INFINITY, false, raw)
                    } else {
                        FixInterval::unbounded(true, raw)
                    }
                }
                MathFn1::Sqrt => {
                    if ia.is_finite_bounded() {
                        let lo = if ia.min <= 0.0 { 0.0 } else { ia.min.sqrt() };
                        let hi = if ia.max <= 0.0 { 0.0 } else { ia.max.sqrt() };
                        FixInterval::bounded(lo, hi, raw)
                    } else if !ia.may_be_nan {
                        FixInterval::half_or_bounded(0.0, f64::INFINITY, false, raw)
                    } else {
                        FixInterval::unbounded(true, raw)
                    }
                }
                MathFn1::Exp => {
                    if ia.is_finite_bounded() {
                        let lo = ia.min.exp();
                        let hi = ia.max.exp();
                        if lo.is_finite() && hi.is_finite() {
                            enclose(lo, hi, raw)
                        } else {
                            FixInterval::half_or_bounded(
                                if lo.is_finite() { lo } else { 0.0 },
                                f64::INFINITY,
                                false,
                                raw,
                            )
                        }
                    } else if !ia.may_be_nan {
                        FixInterval::half_or_bounded(0.0, f64::INFINITY, false, raw)
                    } else {
                        FixInterval::unbounded(true, raw)
                    }
                }
                MathFn1::Atan => {
                    if !ia.may_be_nan {
                        FixInterval::bounded(
                            -std::f64::consts::FRAC_PI_2,
                            std::f64::consts::FRAC_PI_2,
                            raw,
                        )
                    } else {
                        FixInterval::unbounded(true, raw)
                    }
                }
                MathFn1::Tan => {
                    if ia.is_finite_bounded()
                        && ia.min > -std::f64::consts::FRAC_PI_2 + 1e-6
                        && ia.max < std::f64::consts::FRAC_PI_2 - 1e-6
                    {
                        enclose(ia.min.tan(), ia.max.tan(), raw)
                    } else {
                        FixInterval::unbounded(true, raw)
                    }
                }
                _ => FixInterval::unbounded(ia.may_be_nan || ia.may_be_non_finite, raw),
            }
        }
        SigNode::Math2(f, a, b) => {
            let ia = get(*a);
            let ib = get(*b);
            let raw = ia.raw_param_dependent || ib.raw_param_dependent;
            match f {
                MathFn2::Min => eval_min_max(ia, ib, false),
                MathFn2::Max => eval_min_max(ia, ib, true),
                MathFn2::Atan2 => {
                    if !ia.may_be_nan && !ib.may_be_nan {
                        FixInterval::bounded(-std::f64::consts::PI, std::f64::consts::PI, raw)
                    } else {
                        FixInterval::unbounded(true, raw)
                    }
                }
                MathFn2::Pow => {
                    if ia.is_finite_bounded() && ib.is_finite_bounded() && ia.min > 0.0 {
                        let p0 = ia.min.powf(ib.min);
                        let p1 = ia.min.powf(ib.max);
                        let p2 = ia.max.powf(ib.min);
                        let p3 = ia.max.powf(ib.max);
                        let lo = p0.min(p1).min(p2).min(p3);
                        let hi = p0.max(p1).max(p2).max(p3);
                        enclose(lo, hi, raw)
                    } else {
                        FixInterval::unbounded(true, raw)
                    }
                }
            }
        }
        SigNode::Select {
            cond,
            when_true,
            when_false,
        } => {
            if branch_depth > 0 {
                let ic = get(*cond);
                if ic.is_finite_bounded() {
                    if ic.min == 0.0 && ic.max == 0.0 {
                        return eval_branch(
                            graph,
                            program,
                            *when_false,
                            ivs,
                            rec_ivs,
                            overrides,
                            sliders_unbounded,
                            branch_depth - 1,
                        )
                        .with_raw(ic.raw_param_dependent);
                    }
                    if ic.min > 0.0 || ic.max < 0.0 {
                        return eval_branch(
                            graph,
                            program,
                            *when_true,
                            ivs,
                            rec_ivs,
                            overrides,
                            sliders_unbounded,
                            branch_depth - 1,
                        )
                        .with_raw(ic.raw_param_dependent);
                    }
                }

                // Branch-sensitive refinement on finite non-NaN comparisons (`>=`, `>`, `<=`, `<`, `==`).
                if let SigNode::Binary(op, lhs, rhs) = graph.node(*cond) {
                    let il = get(*lhs);
                    let ir = get(*rhs);
                    if il.is_finite_bounded() && ir.is_finite_bounded() {
                        let cond_raw = il.raw_param_dependent || ir.raw_param_dependent;
                        let refinement = match op {
                            BinaryOp::Ge => {
                                let t_l = restrict_to_range(il, ir.min, f64::INFINITY, cond_raw);
                                let f_l = if il.min >= ir.max {
                                    FixInterval::bottom()
                                } else {
                                    restrict_to_range(il, f64::NEG_INFINITY, ir.max, cond_raw)
                                };
                                let t_r = restrict_to_range(ir, f64::NEG_INFINITY, il.max, cond_raw);
                                let f_r = if il.min >= ir.max {
                                    FixInterval::bottom()
                                } else {
                                    restrict_to_range(ir, il.min, f64::INFINITY, cond_raw)
                                };
                                Some((t_l, f_l, t_r, f_r))
                            }
                            BinaryOp::Gt => {
                                let t_l = if il.max <= ir.min {
                                    FixInterval::bottom()
                                } else {
                                    restrict_to_range(il, ir.min, f64::INFINITY, cond_raw)
                                };
                                let f_l = restrict_to_range(il, f64::NEG_INFINITY, ir.max, cond_raw);
                                let t_r = if il.max <= ir.min {
                                    FixInterval::bottom()
                                } else {
                                    restrict_to_range(ir, f64::NEG_INFINITY, il.max, cond_raw)
                                };
                                let f_r = restrict_to_range(ir, il.min, f64::INFINITY, cond_raw);
                                Some((t_l, f_l, t_r, f_r))
                            }
                            BinaryOp::Le => {
                                let t_l = restrict_to_range(il, f64::NEG_INFINITY, ir.max, cond_raw);
                                let f_l = if il.max <= ir.min {
                                    FixInterval::bottom()
                                } else {
                                    restrict_to_range(il, ir.min, f64::INFINITY, cond_raw)
                                };
                                let t_r = restrict_to_range(ir, il.min, f64::INFINITY, cond_raw);
                                let f_r = if il.max <= ir.min {
                                    FixInterval::bottom()
                                } else {
                                    restrict_to_range(ir, f64::NEG_INFINITY, il.max, cond_raw)
                                };
                                Some((t_l, f_l, t_r, f_r))
                            }
                            BinaryOp::Lt => {
                                let t_l = if il.min >= ir.max {
                                    FixInterval::bottom()
                                } else {
                                    restrict_to_range(il, f64::NEG_INFINITY, ir.max, cond_raw)
                                };
                                let f_l = restrict_to_range(il, ir.min, f64::INFINITY, cond_raw);
                                let t_r = if il.min >= ir.max {
                                    FixInterval::bottom()
                                } else {
                                    restrict_to_range(ir, il.min, f64::INFINITY, cond_raw)
                                };
                                let f_r = restrict_to_range(ir, f64::NEG_INFINITY, il.max, cond_raw);
                                Some((t_l, f_l, t_r, f_r))
                            }
                            BinaryOp::Eq => {
                                let inter = il.meet(&ir).with_raw(cond_raw);
                                Some((inter, il, inter, ir))
                            }
                            _ => None,
                        };
                        if let Some((true_lhs, false_lhs, true_rhs, false_rhs)) = refinement {
                            let iv_t = if true_lhs.is_bottom || true_rhs.is_bottom {
                                FixInterval::bottom()
                            } else {
                                let mut ov_t = overrides.to_vec();
                                ov_t.push((*lhs, true_lhs));
                                if *rhs != *lhs {
                                    ov_t.push((*rhs, true_rhs));
                                }
                                eval_branch(
                                    graph,
                                    program,
                                    *when_true,
                                    ivs,
                                    rec_ivs,
                                    &ov_t,
                                    sliders_unbounded,
                                    branch_depth - 1,
                                )
                            };
                            let iv_f = if false_lhs.is_bottom || false_rhs.is_bottom {
                                FixInterval::bottom()
                            } else {
                                let mut ov_f = overrides.to_vec();
                                ov_f.push((*lhs, false_lhs));
                                if *rhs != *lhs {
                                    ov_f.push((*rhs, false_rhs));
                                }
                                eval_branch(
                                    graph,
                                    program,
                                    *when_false,
                                    ivs,
                                    rec_ivs,
                                    &ov_f,
                                    sliders_unbounded,
                                    branch_depth - 1,
                                )
                            };
                            return iv_t.join(&iv_f);
                        }
                    }
                }
            }
            get(*when_true).join(&get(*when_false))
        }
        SigNode::Delay { input, .. } => {
            // Delay lines initialize with `+0.0`, so include `0.0` in the interval.
            get(*input).join(&FixInterval::constant(0.0))
        }
        SigNode::RdTable { .. } => FixInterval::unbounded(true, false),
        SigNode::AudioTable { .. } => FixInterval::unbounded(false, false),
    };

    if let Some(lb) = lerp_bound {
        let met = base_iv.meet(&lb);
        if !met.is_bottom {
            return met;
        }
        return lb;
    }
    base_iv
}

/// Detect contractive scalar affine feedback `y_next = base ± gain * y_prev` (or through a Delay)
/// with `|gain| <= rho < 1`, returning a sound BIBO candidate interval `[-M, +M]`.
fn detect_affine_contraction(
    graph: &SignalGraph,
    group: usize,
    lane: usize,
    next_id: SigId,
    ivs: &[FixInterval],
) -> Option<FixInterval> {
    let matches_rec = |id: SigId| -> bool {
        match graph.node(id) {
            SigNode::RecPrev { group: g, lane: l } => g.0 == group && *l == lane,
            SigNode::Delay { input, .. } => {
                matches!(graph.node(*input), SigNode::RecPrev { group: g, lane: l } if g.0 == group && *l == lane)
            }
            _ => false,
        }
    };
    let pairs: [(SigId, SigId); 2] = match graph.node(next_id) {
        SigNode::Binary(BinaryOp::Add, a, b) => [(*a, *b), (*b, *a)],
        SigNode::Binary(BinaryOp::Sub, a, b) => [(*a, *b), (*a, *b)],
        _ => return None,
    };
    for (base_id, mul_id) in pairs {
        if let SigNode::Binary(BinaryOp::Mul, m1, m2) = graph.node(mul_id) {
            let gain_id = if matches_rec(*m1) {
                *m2
            } else if matches_rec(*m2) {
                *m1
            } else {
                continue;
            };
            let ib = ivs[base_id.0];
            let ig = ivs[gain_id.0];
            if !ib.is_finite_bounded() || !ig.is_finite_bounded() {
                return None;
            }
            let rho = ig.min.abs().max(ig.max.abs());
            if rho >= 1.0 {
                return None;
            }
            let b_mag = ib.min.abs().max(ib.max.abs());
            let denom = next_down_safe(1.0 - rho);
            if denom <= 0.0 {
                return None;
            }
            let bound = b_mag / denom;
            if bound.is_finite() {
                // Never snap downward past `bound`, so the candidate remains inductive
                // under directed-rounding `eval_add_exact`/`eval_mul_exact`.
                let clean = if bound == 0.0 {
                    0.0
                } else {
                    let rounded = bound.round();
                    if bound <= rounded && (rounded - bound) < 1e-12 {
                        rounded
                    } else {
                        next_up_safe(bound * (1.0 + 1e-12))
                    }
                };
                return Some(FixInterval::bounded(
                    -clean,
                    clean,
                    ib.raw_param_dependent || ig.raw_param_dependent,
                ));
            }
        }
    }
    None
}

fn eval_dag_pass(
    graph: &SignalGraph,
    program: &Program,
    rec_ivs: &[Vec<FixInterval>],
    sliders_unbounded: bool,
) -> Vec<FixInterval> {
    let n = graph.nodes.len();
    let mut ivs = vec![FixInterval::bottom(); n];
    for i in 0..n {
        let sid = SigId(i);
        ivs[i] = eval_node(graph, program, sid, &ivs, rec_ivs, &[], sliders_unbounded, 4);
    }
    ivs
}

/// Runs Cousot-Cousot fixed-point interval analysis with threshold widening (`∇_T`),
/// mandatory post-fixpoint soundness verification (`F(X) ⊆ X` with safe fallback to `unbounded`),
/// and contraction narrowing (`Δ`).
pub fn analyze_fixpoint(
    graph: &SignalGraph,
    program: &Program,
    sliders_unbounded: bool,
) -> FixpointResult {
    // Initialize every recursive feedback lane to its causal startup state `+0.0` (`[0, 0]`).
    let mut rec_ivs: Vec<Vec<FixInterval>> = graph
        .rec_groups
        .iter()
        .map(|rg| vec![FixInterval::constant(0.0); rg.width])
        .collect();
    let total_rec_lanes: usize = rec_ivs.iter().map(Vec::len).sum();

    let mut ivs = eval_dag_pass(graph, program, &rec_ivs, sliders_unbounded);

    if total_rec_lanes == 0 {
        return FixpointResult {
            intervals: ivs,
            rec_intervals: rec_ivs,
            ascending_iters: 0,
            narrowing_iters: 0,
            verified_post_fixpoint: true,
            bounded_rec_lanes: 0,
            total_rec_lanes: 0,
        };
    }

    // 1. Ascending Kleene iteration with affine contraction acceleration & finite threshold widening.
    let mut ascending_iters = 0usize;
    let max_asc = 32usize;
    for iter in 0..max_asc {
        ascending_iters = iter + 1;
        let mut changed = false;
        let mut next_rec = rec_ivs.clone();
        for (g_idx, rg) in graph.rec_groups.iter().enumerate() {
            for (lane, &nid) in rg.next.iter().enumerate() {
                let raw_step = ivs[nid.0];
                let candidate = if !rec_ivs[g_idx][lane].subseteq(&raw_step) && iter >= 1 {
                    raw_step
                } else if let Some(bibo) =
                    detect_affine_contraction(graph, g_idx, lane, nid, &ivs)
                {
                    raw_step.join(&bibo)
                } else {
                    raw_step
                };
                let joined = rec_ivs[g_idx][lane].join(&candidate);
                let widened = if iter >= 2 {
                    rec_ivs[g_idx][lane].widen_thresholds(&joined)
                } else {
                    joined
                };
                if widened != rec_ivs[g_idx][lane] {
                    next_rec[g_idx][lane] = widened;
                    changed = true;
                }
            }
        }
        rec_ivs = next_rec;
        ivs = eval_dag_pass(graph, program, &rec_ivs, sliders_unbounded);
        if !changed {
            break;
        }
    }

    // 2. Mandatory post-fixpoint soundness verification: ensure `0.0 ∈ X` and `F(X) ⊆ X`
    //    for every feedback lane. Any lane failing inclusion is widened toward `unbounded`
    //    and re-verified; if still not inductive, safely fall back all lanes to `unbounded`.
    let zero = FixInterval::constant(0.0);
    let mut verified_post_fixpoint = false;
    for attempt in 0..(total_rec_lanes + 2) {
        let mut all_ok = true;
        for (g_idx, rg) in graph.rec_groups.iter().enumerate() {
            for (lane, &nid) in rg.next.iter().enumerate() {
                let f_val = ivs[nid.0].join(&zero);
                if !f_val.subseteq(&rec_ivs[g_idx][lane]) {
                    let joined = rec_ivs[g_idx][lane].join(&f_val);
                    if attempt >= 1
                        || !joined.is_finite_bounded()
                        || (joined.max - joined.min) > 1e12
                    {
                        rec_ivs[g_idx][lane] =
                            FixInterval::unbounded(true, joined.raw_param_dependent);
                    } else {
                        rec_ivs[g_idx][lane] = joined;
                    }
                    all_ok = false;
                }
            }
        }
        ivs = eval_dag_pass(graph, program, &rec_ivs, sliders_unbounded);
        if all_ok {
            verified_post_fixpoint = true;
            break;
        }
    }

    if !verified_post_fixpoint {
        // Belt-and-suspenders soundness fallback: widen all recursive lanes to unbounded.
        for lanes in &mut rec_ivs {
            for iv in lanes {
                *iv = FixInterval::unbounded(true, iv.raw_param_dependent);
            }
        }
        ivs = eval_dag_pass(graph, program, &rec_ivs, sliders_unbounded);
        verified_post_fixpoint = graph.rec_groups.iter().enumerate().all(|(g_idx, rg)| {
            rg.next
                .iter()
                .enumerate()
                .all(|(lane, &nid)| ivs[nid.0].join(&zero).subseteq(&rec_ivs[g_idx][lane]))
        });
    }

    // 3. Contraction narrowing (`Δ`): tighten widened post-fixpoint bounds while preserving `F(X) ⊆ X`.
    let mut narrowing_iters = 0usize;
    if verified_post_fixpoint {
        for iter in 0..8usize {
            let mut changed = false;
            let mut candidate_rec = rec_ivs.clone();
            for (g_idx, rg) in graph.rec_groups.iter().enumerate() {
                for (lane, &nid) in rg.next.iter().enumerate() {
                    let startup_joined = ivs[nid.0].join(&zero);
                    let narrowed = rec_ivs[g_idx][lane].meet(&startup_joined);
                    if !narrowed.is_bottom
                        && zero.subseteq(&narrowed)
                        && narrowed != rec_ivs[g_idx][lane]
                    {
                        candidate_rec[g_idx][lane] = narrowed;
                        changed = true;
                    }
                }
            }
            if !changed {
                break;
            }
            let cand_ivs = eval_dag_pass(graph, program, &candidate_rec, sliders_unbounded);
            let sound = graph.rec_groups.iter().enumerate().all(|(g_idx, rg)| {
                rg.next.iter().enumerate().all(|(lane, &nid)| {
                    cand_ivs[nid.0]
                        .join(&zero)
                        .subseteq(&candidate_rec[g_idx][lane])
                })
            });
            if sound {
                narrowing_iters = iter + 1;
                rec_ivs = candidate_rec;
                ivs = cand_ivs;
            } else {
                break;
            }
        }
    }

    let bounded_rec_lanes = rec_ivs
        .iter()
        .flat_map(|lanes| lanes.iter())
        .filter(|iv| iv.is_finite_bounded())
        .count();

    FixpointResult {
        intervals: ivs,
        rec_intervals: rec_ivs,
        ascending_iters,
        narrowing_iters,
        verified_post_fixpoint,
        bounded_rec_lanes,
        total_rec_lanes,
    }
}

/// Computes sound conservative [`Interval`] bounds for every node in `graph` via
/// Cousot-Cousot fixed-point interval analysis.
pub fn infer_intervals_fixpoint(
    graph: &SignalGraph,
    program: &Program,
    sliders_unbounded: bool,
) -> Vec<Interval> {
    let res = analyze_fixpoint(graph, program, sliders_unbounded);
    res.intervals
        .into_iter()
        .map(FixInterval::to_interval)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn directed_rounding_encloses_true_real_arithmetic() {
        // 1.0 + 1e-16 rounds back to 1.0 under round-to-nearest; directed upper bound must exceed 1.0.
        let one = FixInterval::bounded(1.0, 1.0, false);
        let eps = FixInterval::bounded(1e-16, 1e-16, false);
        let sum = eval_add_exact(one, eps);
        assert!(sum.max > 1.0, "expected sum.max > 1.0, got {}", sum.max);

        // 1.0 - 1e-16 rounds back to 1.0; directed lower bound must be strictly below 1.0.
        let diff = eval_sub_exact(one, eps);
        assert!(diff.min < 1.0, "expected diff.min < 1.0, got {}", diff.min);

        // 0.1 * 0.1 = 0.010000000000000002 in binary64, exceeding exact real 0.01.
        let tenth = FixInterval::bounded(0.1, 0.1, false);
        let prod = eval_mul_exact(tenth, tenth);
        assert!(prod.min < 0.1 * 0.1, "expected prod.min < 0.1*0.1, got {}", prod.min);
        assert!(prod.max > 0.1 * 0.1, "expected prod.max > 0.1*0.1, got {}", prod.max);

        // Half-bounded addition/multiplication also round outward.
        let pos_unbounded = FixInterval::half_or_bounded(1.0, f64::INFINITY, false, false);
        let hb_add = eval_add_exact(pos_unbounded, FixInterval::bounded(1e-16, 1e-16, false));
        assert!(hb_add.min < 1.0, "expected hb_add.min < 1.0, got {}", hb_add.min);
        // Exact small integers stay crisp.
        let int_add = eval_add_exact(
            FixInterval::bounded(1.0, 2.0, false),
            FixInterval::bounded(3.0, 4.0, false),
        );
        assert_eq!((int_add.min, int_add.max), (4.0, 6.0));
        let hb_add_nonint = eval_add_exact(
            FixInterval::half_or_bounded(0.1, f64::INFINITY, false, false),
            FixInterval::bounded(0.2, 0.2, false),
        );
        assert!(hb_add_nonint.min < 0.1 + 0.2);

        let hb_mul = eval_mul_exact(
            FixInterval::half_or_bounded(0.1, f64::INFINITY, false, false),
            FixInterval::bounded(0.1, 0.1, false),
        );
        assert!(hb_mul.min < 0.1 * 0.1 && hb_mul.min >= 0.0);

        // Division: 1.0 / 3.0 rounds outward; exact integer division 6.0 / 3.0 stays crisp.
        let three = FixInterval::bounded(3.0, 3.0, false);
        let third = eval_div_exact(one, three);
        assert!(third.min < 1.0 / 3.0 && third.max > 1.0 / 3.0);
        let two = eval_div_exact(FixInterval::bounded(6.0, 6.0, false), three);
        assert_eq!((two.min, two.max), (2.0, 2.0));
        // Division across zero remains unbounded.
        let across_zero = eval_div_exact(one, FixInterval::bounded(-1.0, 1.0, false));
        assert!(!across_zero.is_finite_bounded());
    }
}
