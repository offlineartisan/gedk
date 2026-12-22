//! REAPER JSFX (`--target jsfx`) EEL2 code generator for functional Signal Graph IR.
//!
//! Emits rate-hoisted `@init`, `@slider`, `@block`, and `@sample` sections from the normalized
//! [`CompiledGraph`], sharing the existing header, buffer layout, `PanelLink` globals/buffers,
//! and `@gfx` emission in `crate::codegen`.

use std::collections::{HashMap, HashSet};
use std::fmt::Write as _;

use crate::ir::Program;

use super::{
    BinaryOp, CompiledGraph, DelayPlan, DelayStorage, FftWindow, MathFn1, MathFn2, MidiSignal,
    MidiUsage, SigId, SigNode, SignalGraph, TailReportIr, TapKind, UnaryOp, VoiceMidiField,
};

fn align_single_block(cursor: u64, length: u64) -> u64 {
    const BLOCK: u64 = crate::memory::BLOCK;
    if length > 0 && length <= BLOCK && cursor / BLOCK != (cursor + length - 1) / BLOCK {
        cursor.next_multiple_of(BLOCK)
    } else {
        cursor
    }
}

struct JsfxFftLayout {
    ring_off: u64,
    win_off: u64,
    smooth_off: u64,
    work_off: u64,
}

#[derive(Default)]
struct JsfxMidiLayout {
    q_off: u64,
    q_st: u64,
    q_d1: u64,
    q_d2: u64,
    ov_rel: u64,
    mono_note_stk: u64,
    mono_vel_stk: u64,
    v_gate: u64,
    v_note: u64,
    v_freq: u64,
    v_vel: u64,
    v_trig: u64,
    v_age: u64,
    v_rank: u64,
    cc_val: u64,
    ov_cc_has: u64,
    ov_cc_val: u64,
}

impl JsfxMidiLayout {
    fn allocate(mu: &MidiUsage, cursor: &mut u64) -> Self {
        let mut l = Self::default();
        if mu.is_empty() {
            return l;
        }
        l.q_off = *cursor;
        l.q_st = l.q_off + 256;
        l.q_d1 = l.q_st + 256;
        l.q_d2 = l.q_d1 + 256;
        l.ov_rel = l.q_d2 + 256;
        *cursor = cursor.saturating_add(4 * 256 + 128);
        if mu.uses_mono {
            l.mono_note_stk = *cursor;
            l.mono_vel_stk = *cursor + 128;
            *cursor = cursor.saturating_add(256);
        }
        if mu.poly_voice_count > 0 {
            let v = mu.poly_voice_count as u64;
            l.v_gate = *cursor;
            l.v_note = l.v_gate + v;
            l.v_freq = l.v_note + v;
            l.v_vel = l.v_freq + v;
            l.v_trig = l.v_vel + v;
            l.v_age = l.v_trig + v;
            l.v_rank = l.v_age + v;
            *cursor = cursor.saturating_add(7 * v);
        }
        if !mu.used_ccs.is_empty() {
            let k = mu.used_ccs.len() as u64;
            l.cc_val = *cursor;
            l.ov_cc_has = l.cc_val + k;
            l.ov_cc_val = l.ov_cc_has + k;
            *cursor = cursor.saturating_add(3 * k);
        }
        l
    }

    fn signal_expr(&self, sig: MidiSignal, mu: &MidiUsage) -> String {
        match sig {
            MidiSignal::MonoGate => "__fn_m_gate".to_string(),
            MidiSignal::MonoNote => "__fn_m_note".to_string(),
            MidiSignal::MonoFreq => "__fn_m_freq".to_string(),
            MidiSignal::MonoVelocity => "__fn_m_vel".to_string(),
            MidiSignal::MonoTrigger => "__fn_m_trig".to_string(),
            MidiSignal::Bend => "__fn_m_bend".to_string(),
            MidiSignal::Aftertouch => "__fn_m_at".to_string(),
            MidiSignal::Cc(cc) => {
                let slot = mu.cc_slot(cc).expect("used CC registered in MidiUsage") as u64;
                format!("({})[0]", self.cc_val + slot)
            }
            MidiSignal::Voice { voice, field } => {
                let base = match field {
                    VoiceMidiField::Gate => self.v_gate,
                    VoiceMidiField::Note => self.v_note,
                    VoiceMidiField::Freq => self.v_freq,
                    VoiceMidiField::Velocity => self.v_vel,
                    VoiceMidiField::Trigger => self.v_trig,
                };
                format!("({})[0]", base + voice as u64)
            }
        }
    }
}

// Note on EEL2 x86-64 SSE comparisons: `===`/`!==`/`<`/`<=` do not check the SSE parity flag on
// `ucomisd`, so `NaN === x` and `NaN < x` evaluate to 1. Only `>` (`seta`) and `>=` (`setae`)
// evaluate to 0 on unordered (`NaN`) operands across both x86-64 and ARM64. All helpers and
// comparisons below are therefore expressed purely in terms of `>` and `>=`.
const JSFX_FN_HELPERS: &str = r#"function __fn_div(a, b) ( ((b >= 0) && (0 >= b)) ? 0 : (a / b); );
function __fn_trunc(x) ( ((x >= 0) || (0 > x)) ? ((x >= 0) ? floor(x) : ceil(x)) : x; );
function __fn_rem_norm(x, y) local(t) (
  (y > x) ? x : (
    t = y;
    while (((x * 0.5) >= t) && ((t + t) > t)) ( t += t; );
    while ((x >= y) && (t >= y)) (
      (x >= t) ? ( x -= t; );
      t *= 0.5;
    );
    x;
  );
);
function __fn_rem(a, b) local(s, x, y, ys, sc) (
  ((b >= 0) && (0 >= b)) ? 0 : (
    ((!((a - a) >= 0)) || (!((b >= 0) || (0 > b)))) ? (exp(1000) - exp(1000)) : (
      s = (0 > a) ? -1 : 1;
      x = abs(a);
      y = abs(b);
      (!((y - y) >= 0)) ? a : (
        (y > x) ? a : (
          (pow(2, -900) > y) ? (
            sc = pow(2, 128);
            ys = y * sc;
            (ys >= pow(2, -1020)) ? (
              (x >= ys) ? ( x = __fn_rem_norm(x, ys); );
              x = __fn_rem_norm(x * sc, ys);
              s * (x * pow(2, -128));
            ) : 0;
          ) : (
            s * __fn_rem_norm(x, y);
          );
        );
      );
    );
  );
);
function __fn_round(x) ( ((x >= 0) || (0 > x)) ? ((x >= 0) ? floor(x + 0.5) : ceil(x - 0.5)) : x; );
function __fn_sqrt(x) ( (0 > x) ? 0 : sqrt(x); );
function __fn_ln(x) ( (x > 0) ? log(x) : 0; );
function __fn_log10(x) ( (x > 0) ? log10(x) : 0; );
function __fn_log2(x) ( (x > 0) ? (log(x) / log(2)) : 0; );
function __fn_invsqrt(x) ( (x > 0) ? (1 / sqrt(x)) : 0; );
function __fn_sign(x) ( (x > 0) ? 1 : ((0 > x) ? -1 : 0); );
function __fn_min(a, b) ( (!((a >= 0) || (0 > a))) ? b : ((!((b >= 0) || (0 > b))) ? a : ((a > b) ? b : a)); );
function __fn_max(a, b) ( (!((a >= 0) || (0 > a))) ? b : ((!((b >= 0) || (0 > b))) ? a : ((b > a) ? b : a)); );
function __fn_truthy(x) ( (x > 0) || (0 > x); );
function __fn_sat(x, upper) local(t) (
  ((x - x) >= 0) ? (
    t = (x >= 0) ? floor(x) : ceil(x);
    (t > 0) ? ((t >= upper) ? upper : t) : 0;
  ) : 0;
);
function __fn_tap_idx(x, len) local(t) (
  ((x - x) >= 0) ? (
    t = (x >= 0) ? floor(x) : ceil(x);
    ((t >= 0) && (len > t)) ? t : -1;
  ) : -1;
);
function __fn_bit_shl(a, b) local(s) ( s = (b|0) & 63; (a|0) << s; );
function __fn_bit_shr(a, b) local(s) ( s = (b|0) & 63; (a|0) >> s; );
function __fn_audio_read(base, frames, chs, frame, ch) local(fi, ci) (
  (((frame - frame) >= 0) && ((ch - ch) >= 0)) ? (
    fi = (frame >= 0) ? floor(frame) : ceil(frame);
    ci = (ch >= 0) ? floor(ch) : ceil(ch);
    ((fi >= 0) && (frames > fi) && (ci >= 0) && (chs > ci)) ? (base + fi * chs + ci)[0] : 0;
  ) : 0;
);
"#;

/// Emitted JSFX section bodies for a functional DSP program.
pub struct JsfxFunctionalSections {
    pub init_code: String,
    pub slider_code: String,
    pub block_code: String,
    pub sample_code: String,
    pub mem_base: u64,
    pub mem_used: u64,
}

/// Emits the JSFX section bodies (`@init`, `@slider`, `@block`, `@sample`) for `compiled`.
pub fn emit_sections(
    program: &Program,
    compiled: &CompiledGraph,
    global_names: &[String],
    asset_filename_slots: &HashMap<usize, usize>,
) -> JsfxFunctionalSections {
    let graph = &compiled.graph;
    let mut base_mem = program
        .buffers
        .iter()
        .map(|b| b.offset.saturating_add(b.length))
        .max()
        .unwrap_or(0);
    if let Some(midi) = &program.functional_midi {
        base_mem = base_mem.max(
            midi.jsfx_mem_base
                .saturating_add(super::midi_codegen::JSFX_USE_MIDI_MEM_SLOTS),
        );
    }

    // Lay out compiler-managed JSFX memory for tables, delays, MIDI, FFTs, and audio assets.
    let mut cursor = base_mem;
    let mut table_offsets: Vec<u64> = Vec::with_capacity(graph.tables.len());
    for td in &graph.tables {
        table_offsets.push(cursor);
        cursor = cursor.saturating_add(td.size as u64);
    }

    let mut delay_plans: HashMap<SigId, &DelayPlan> = HashMap::new();
    let mut delay_mem_layout: HashMap<SigId, (u64, usize, usize)> = HashMap::new(); // (offset, cap, mask)
    for dp in &compiled.delay_plans {
        delay_plans.insert(dp.node, dp);
        match dp.storage {
            DelayStorage::ShiftArray(m) => {
                let cap = (m + 1).next_power_of_two();
                delay_mem_layout.insert(dp.node, (cursor, cap, cap - 1));
                cursor = cursor.saturating_add(cap as u64);
            }
            DelayStorage::RingBuffer { cap, mask } => {
                delay_mem_layout.insert(dp.node, (cursor, cap, mask));
                cursor = cursor.saturating_add(cap as u64);
            }
            _ => {}
        }
    }

    let midi_layout = JsfxMidiLayout::allocate(&compiled.midi_usage, &mut cursor);

    // Lay out FFT spectral analysis buffers, aligning each FFT work buffer inside a single 65,536-slot block.
    let mut fft_layouts: HashMap<usize, JsfxFftLayout> = HashMap::new();
    for (t_idx, tap) in graph.taps.iter().enumerate() {
        if let TapKind::DisplayFftMagnitude { size, .. } = &tap.kind {
            let sz = *size as u64;
            let half = sz / 2;
            let ring_off = cursor;
            cursor = cursor.saturating_add(sz);
            let win_off = cursor;
            cursor = cursor.saturating_add(sz);
            let smooth_off = cursor;
            cursor = cursor.saturating_add(half);
            let work_off = align_single_block(cursor, sz);
            cursor = work_off.saturating_add(sz);
            fft_layouts.insert(
                t_idx,
                JsfxFftLayout {
                    ring_off,
                    win_off,
                    smooth_off,
                    work_off,
                },
            );
        }
    }

    // Lay out referenced audio asset sample buffers in deterministic index order.
    let mut used_assets: Vec<usize> = graph
        .nodes
        .iter()
        .filter_map(|n| match n {
            SigNode::AudioTable { asset, .. } => Some(*asset),
            _ => None,
        })
        .collect();
    used_assets.sort_unstable();
    used_assets.dedup();
    let mut asset_mem_offsets: HashMap<usize, u64> = HashMap::new();
    for &aid in &used_assets {
        if let Some(def) = program.audio_assets.get(aid) {
            asset_mem_offsets.insert(aid, cursor);
            let slots = (def.frames as u64).saturating_mul(def.channels as u64);
            cursor = cursor.saturating_add(slots);
        }
    }

    let mut table_node_elide: HashMap<SigId, bool> = HashMap::new();
    for tp in &compiled.table_plans {
        for &(sid, elide) in &tp.node_elide_saturation {
            table_node_elide.insert(sid, elide);
        }
    }

    let mut cached_nodes: HashSet<SigId> = HashSet::new();
    for &id in compiled
        .init_order
        .iter()
        .chain(&compiled.slider_only_order)
        .chain(&compiled.transport_only_order)
        .chain(&compiled.slider_and_transport_order)
    {
        cached_nodes.insert(id);
    }

    let ctx = JsfxCtx {
        program,
        graph,
        cached_nodes: &cached_nodes,
        table_offsets: &table_offsets,
        table_node_elide: &table_node_elide,
        delay_mem_layout: &delay_mem_layout,
        asset_mem_offsets: &asset_mem_offsets,
        midi_usage: &compiled.midi_usage,
        midi_layout: &midi_layout,
    };

    // ----- @init -----
    let mut init_code = String::with_capacity(4096);
    // Disable JSFX anti-denormal input noise injection so silent `0.0` samples match native Rust.
    init_code.push_str("ext_nodenorm = 1;\n");
    init_code.push_str(JSFX_FN_HELPERS);
    init_code.push('\n');

    // Emit `@slider` and `@block` update helpers so `@init`, `@slider`, and `@block` share them cleanly.
    init_code.push_str("function __fn_eval_slider() (\n");
    for &sid in &compiled.slider_only_order {
        let expr = ctx.emit_node_expr(sid);
        let _ = writeln!(init_code, "  __fn_c_{} = {expr};", sid.0);
    }
    for &sid in &compiled.slider_and_transport_order {
        let expr = ctx.emit_node_expr(sid);
        let _ = writeln!(init_code, "  __fn_c_{} = {expr};", sid.0);
    }
    init_code.push_str("  0;\n);\n");

    init_code.push_str("function __fn_eval_block() (\n");
    for &sid in &compiled.transport_only_order {
        let expr = ctx.emit_node_expr(sid);
        let _ = writeln!(init_code, "  __fn_c_{} = {expr};", sid.0);
    }
    for &sid in &compiled.slider_and_transport_order {
        let expr = ctx.emit_node_expr(sid);
        let _ = writeln!(init_code, "  __fn_c_{} = {expr};", sid.0);
    }
    init_code.push_str("  0;\n);\n");

    // Zero recursive & delay state.
    for rg in &graph.rec_groups {
        for lane in 0..rg.width {
            let _ = writeln!(init_code, "__fn_rec_{}_{lane} = 0;", rg.id.0);
        }
    }
    for dp in &compiled.delay_plans {
        let id = dp.node.0;
        match dp.storage {
            DelayStorage::Zero => {}
            DelayStorage::Scalar1 => {
                let _ = writeln!(init_code, "__fn_del_{id} = 0;");
            }
            DelayStorage::Scalar2 => {
                let _ = writeln!(init_code, "__fn_del_{id}_0 = 0; __fn_del_{id}_1 = 0;");
            }
            DelayStorage::ShiftArray(_) | DelayStorage::RingBuffer { .. } => {
                let (off, cap, _) = delay_mem_layout[&dp.node];
                let _ = writeln!(init_code, "memset({off}, 0, {cap});");
                let _ = writeln!(init_code, "__fn_del_{id}_iota = 0;");
            }
        }
    }
    // Zero display ring cursors and initialize FFT magnitude analyzers.
    for (t_idx, tap) in graph.taps.iter().enumerate() {
        match &tap.kind {
            TapKind::DisplayRing {
                display_decl_idx, ..
            } => {
                let _ = writeln!(init_code, "__fn_disp_{display_decl_idx}_pos = 0;");
            }
            TapKind::DisplayFftMagnitude {
                buffer_id,
                size,
                window,
                db,
                floor,
                ..
            } => {
                let layout = &fft_layouts[&t_idx];
                let disp_off = program.buffers[*buffer_id].offset;
                let half = *size / 2;
                let mask = *size - 1;
                let sum_w = window.sum(*size);
                let scale_dc = jsfx_f64(0.5_f64 / sum_w);
                let scale_ac = jsfx_f64(1.0_f64 / sum_w);
                let floor_lit = jsfx_f64(*floor);

                // Emit per-analyzer FFT publish helper.
                let _ = writeln!(
                    init_code,
                    "function __fn_fft_run_{t_idx}(raw_alpha) local(a, oma, n, k, re, im, mag, sm, m, v) ("
                );
                let _ = writeln!(
                    init_code,
                    "  a = ((raw_alpha - raw_alpha) >= 0) ? ((raw_alpha > 0) ? ((raw_alpha >= 0.999999999999) ? 0.999999999999 : raw_alpha) : 0) : 0;"
                );
                let _ = writeln!(init_code, "  oma = 1 - a;");
                let _ = writeln!(init_code, "  n = 0;");
                let _ = writeln!(init_code, "  loop({size},");
                if *window == FftWindow::Rect {
                    let _ = writeln!(
                        init_code,
                        "    ({} + n)[0] = ({} + (((__fn_fft_{t_idx}_wpos + n) | 0) & {mask}))[0];",
                        layout.work_off, layout.ring_off
                    );
                } else {
                    let _ = writeln!(
                        init_code,
                        "    ({} + n)[0] = ({} + (((__fn_fft_{t_idx}_wpos + n) | 0) & {mask}))[0] * ({} + n)[0];",
                        layout.work_off, layout.ring_off, layout.win_off
                    );
                }
                let _ = writeln!(init_code, "    n += 1;");
                let _ = writeln!(init_code, "  );");
                let _ = writeln!(init_code, "  fft_real({}, {size});", layout.work_off);
                let _ = writeln!(init_code, "  fft_permute({}, {half});", layout.work_off);
                // DC bin (k = 0): `work[0]` is `2 * X[0]`, `work[1]` is `2 * X[Nyquist]` (omitted).
                let _ = writeln!(
                    init_code,
                    "  mag = abs(({})[0]) * ({scale_dc});",
                    layout.work_off
                );
                let _ = writeln!(
                    init_code,
                    "  sm = (__fn_fft_{t_idx}_seed > 0.5) ? (a * ({})[0] + oma * mag) : mag;",
                    layout.smooth_off
                );
                let _ = writeln!(init_code, "  ({})[0] = sm;", layout.smooth_off);
                if *db {
                    let _ = writeln!(
                        init_code,
                        "  m = (sm > 0.000001) ? sm : 0.000001;"
                    );
                    let _ = writeln!(init_code, "  v = 20 * log10(m);");
                    let _ = writeln!(
                        init_code,
                        "  ({disp_off})[0] = (v > ({floor_lit})) ? v : ({floor_lit});"
                    );
                } else {
                    let _ = writeln!(init_code, "  ({disp_off})[0] = sm;");
                }
                // AC bins (k = 1 .. half - 1).
                let _ = writeln!(init_code, "  k = 1;");
                let _ = writeln!(init_code, "  loop({},", half.saturating_sub(1));
                let _ = writeln!(
                    init_code,
                    "    re = ({} + k * 2)[0];",
                    layout.work_off
                );
                let _ = writeln!(
                    init_code,
                    "    im = ({} + k * 2 + 1)[0];",
                    layout.work_off
                );
                let _ = writeln!(
                    init_code,
                    "    mag = sqrt(re * re + im * im) * ({scale_ac});"
                );
                let _ = writeln!(
                    init_code,
                    "    sm = (__fn_fft_{t_idx}_seed > 0.5) ? (a * ({} + k)[0] + oma * mag) : mag;",
                    layout.smooth_off
                );
                let _ = writeln!(init_code, "    ({} + k)[0] = sm;", layout.smooth_off);
                if *db {
                    let _ = writeln!(
                        init_code,
                        "    m = (sm > 0.000001) ? sm : 0.000001;"
                    );
                    let _ = writeln!(init_code, "    v = 20 * log10(m);");
                    let _ = writeln!(
                        init_code,
                        "    ({disp_off} + k)[0] = (v > ({floor_lit})) ? v : ({floor_lit});"
                    );
                } else {
                    let _ = writeln!(init_code, "    ({disp_off} + k)[0] = sm;");
                }
                let _ = writeln!(init_code, "    k += 1;");
                let _ = writeln!(init_code, "  );");
                let _ = writeln!(init_code, "  __fn_fft_{t_idx}_seed = 1;");
                let _ = writeln!(init_code, "  0;");
                let _ = writeln!(init_code, ");");

                // Initialize ring, smoothed, window, and output display buffers.
                let _ = writeln!(init_code, "memset({}, 0, {size});", layout.ring_off);
                let _ = writeln!(init_code, "memset({}, 0, {half});", layout.smooth_off);
                if *db {
                    let _ = writeln!(init_code, "__fn_fi = 0;");
                    let _ = writeln!(init_code, "loop({half},");
                    let _ = writeln!(init_code, "  ({disp_off} + __fn_fi)[0] = {floor_lit};");
                    let _ = writeln!(init_code, "  __fn_fi += 1;");
                    let _ = writeln!(init_code, ");");
                } else {
                    let _ = writeln!(init_code, "memset({disp_off}, 0, {half});");
                }
                if *window != FftWindow::Rect {
                    let _ = writeln!(init_code, "__fn_fi = 0;");
                    let _ = writeln!(init_code, "loop({size},");
                    let w_expr = match window {
                        FftWindow::Hann => format!("0.5 - 0.5 * cos(2 * $pi * __fn_fi / {size})"),
                        FftWindow::Hamming => {
                            format!("0.54 - 0.46 * cos(2 * $pi * __fn_fi / {size})")
                        }
                        FftWindow::Blackman => format!(
                            "0.42 - 0.5 * cos(2 * $pi * __fn_fi / {size}) + 0.08 * cos(4 * $pi * __fn_fi / {size})"
                        ),
                        FftWindow::Rect => unreachable!(),
                    };
                    let _ = writeln!(init_code, "  ({} + __fn_fi)[0] = {w_expr};", layout.win_off);
                    let _ = writeln!(init_code, "  __fn_fi += 1;");
                    let _ = writeln!(init_code, ");");
                }
                let _ = writeln!(init_code, "__fn_fft_{t_idx}_wpos = 0;");
                let _ = writeln!(init_code, "__fn_fft_{t_idx}_cnt = {size};");
                let _ = writeln!(init_code, "__fn_fft_{t_idx}_seed = 0;");
            }
            _ => {}
        }
    }
    // Load staged audio assets into JSFX RAM before Init-rate nodes run.
    for &aid in &used_assets {
        if let (Some(def), Some(&off), Some(&slot)) = (
            program.audio_assets.get(aid),
            asset_mem_offsets.get(&aid),
            asset_filename_slots.get(&aid),
        ) {
            let total_samples = (def.frames as u64).saturating_mul(def.channels as u64);
            if total_samples > 0 {
                let _ = writeln!(init_code, "memset({off}, 0, {total_samples});");
                let _ = writeln!(init_code, "__fn_ah = file_open({slot});");
                let _ = writeln!(init_code, "(__fn_ah >= 0) ? (");
                let _ = writeln!(init_code, "  file_riff(__fn_ah, __fn_ach, __fn_asr);");
                let _ = writeln!(init_code, "  file_mem(__fn_ah, {off}, {total_samples});");
                let _ = writeln!(init_code, "  file_close(__fn_ah);");
                let _ = writeln!(init_code, ");");
            }
        }
    }
    // Fill `rdtable`s.
    for (t_idx, td) in graph.tables.iter().enumerate() {
        let off = table_offsets[t_idx];
        let mut memo = HashMap::new();
        let expr = emit_jsfx_table_init_expr(graph, td.init_expr, &mut memo);
        let _ = writeln!(init_code, "__fn_ti = 0;");
        let _ = writeln!(init_code, "loop({},", td.size);
        let _ = writeln!(init_code, "  ({off} + __fn_ti)[0] = {expr};");
        let _ = writeln!(init_code, "  __fn_ti += 1;");
        let _ = writeln!(init_code, ");");
    }
    // Evaluate `Init`-rate cached scalars.
    for &sid in &compiled.init_order {
        let expr = ctx.emit_node_expr(sid);
        let _ = writeln!(init_code, "__fn_c_{} = {expr};", sid.0);
    }
    // Emit declarative `report` (`pdc_delay`, `ext_tail_size`, `ext_gr_meter`) in `@init`.
    if let Some((lat_sid, _)) = graph.report.latency_samples {
        let expr = if cached_nodes.contains(&lat_sid) {
            format!("__fn_c_{}", lat_sid.0)
        } else {
            let mut memo = HashMap::new();
            emit_jsfx_table_init_expr(graph, lat_sid, &mut memo)
        };
        let _ = writeln!(init_code, "__fn_hr = ({expr});");
        init_code.push_str(
            "pdc_delay = ((__fn_hr - __fn_hr) >= 0) ? ((__fn_hr > 0) ? floor(__fn_hr + 0.5) : 0) : 0;\n",
        );
        init_code.push_str("pdc_bot_ch = 0;\n");
        let _ = writeln!(init_code, "pdc_top_ch = {};", graph.outputs.len());
        if !compiled.midi_usage.is_empty() || program.functional_midi.is_some() {
            init_code.push_str("pdc_midi = 1;\n");
        }
    }
    if let Some((tail_rep, _)) = graph.report.tail_samples {
        match tail_rep {
            TailReportIr::None => {
                if compiled.stateless_silence_from_silence && program.functional_midi.is_none() {
                    init_code.push_str("ext_tail_size = -2;\n");
                } else {
                    init_code.push_str("ext_tail_size = 0;\n");
                }
            }
            TailReportIr::Infinite => {
                init_code.push_str("ext_tail_size = -1;\n");
            }
            TailReportIr::Samples(tail_sid) => {
                let expr = if cached_nodes.contains(&tail_sid) {
                    format!("__fn_c_{}", tail_sid.0)
                } else {
                    let mut memo = HashMap::new();
                    emit_jsfx_table_init_expr(graph, tail_sid, &mut memo)
                };
                let _ = writeln!(init_code, "__fn_hr = ({expr});");
                init_code.push_str(
                    "ext_tail_size = ((__fn_hr - __fn_hr) >= 0) ? ((__fn_hr > 0) ? floor(__fn_hr + 0.5) : 0) : 0;\n",
                );
            }
        }
    }
    if graph.report.gain_reduction_db.is_some() {
        init_code.push_str("ext_gr_meter = 0;\n");
    }
    init_code.push_str("__fn_eval_slider();\n");
    init_code.push_str("__fn_eval_block();\n");
    let has_use_midi = program.functional_midi.is_some();
    emit_jsfx_midi_init(&compiled.midi_usage, &midi_layout, has_use_midi, &mut init_code);
    let mut use_midi_block = String::new();
    if let Some(midi) = &program.functional_midi {
        let (um_init, um_block) = super::midi_codegen::emit_jsfx_use_midi(
            program,
            midi,
            midi.jsfx_mem_base,
            !compiled.midi_usage.is_empty(),
        );
        init_code.push_str(&um_init);
        use_midi_block = um_block;
    }

    // ----- @slider & @block -----
    let slider_code = "__fn_eval_slider();\n".to_string();
    let mut block_code = "__fn_eval_block();\n".to_string();
    if !compiled.midi_usage.is_empty() {
        if has_use_midi {
            block_code.push_str("__fn_midi_prepare_block();\n");
            block_code.push_str(&use_midi_block);
            block_code.push_str("__fn_midi_finalize_block();\n");
        } else {
            block_code.push_str("__fn_midi_begin_block();\n");
        }
    } else if has_use_midi {
        block_code.push_str(&use_midi_block);
    }

    // ----- @sample -----
    let mut sample_code = String::with_capacity(4096);
    if !compiled.midi_usage.is_empty() {
        sample_code.push_str("__fn_midi_advance();\n");
    }
    // Snapshot input channels first so `.swap()` or permutations never clobber unread `spl`!
    let mut used_inputs: Vec<usize> = graph
        .nodes
        .iter()
        .filter_map(|n| match n {
            SigNode::Input(ch) => Some(*ch),
            _ => None,
        })
        .collect();
    used_inputs.sort_unstable();
    used_inputs.dedup();
    for ch in used_inputs {
        let _ = writeln!(sample_code, "__fn_in_{ch} = spl{ch};");
    }

    for &sid in &compiled.sample_order {
        match graph.node(sid) {
            SigNode::Delay { input, delay, .. } => {
                let dp = delay_plans[&sid];
                let ei = ctx.operand_ref(*input);
                let ed = ctx.operand_ref(*delay);
                ctx.emit_delay_stmt(sid, &ei, &ed, dp, &mut sample_code);
            }
            _ => {
                let expr = ctx.emit_node_expr(sid);
                let _ = writeln!(sample_code, "__fn_v_{} = {expr};", sid.0);
            }
        }
    }

    // Snapshot next feedback values, panel taps, and outputs BEFORE committing `__fn_rec_*`
    // so bare `RecPrev` outputs or taps observe the pre-update sample state.
    for rg in &graph.rec_groups {
        for (lane, &next_id) in rg.next.iter().enumerate() {
            let ev = ctx.operand_ref(next_id);
            let _ = writeln!(sample_code, "__fn_nr_{}_{lane} = {ev};", rg.id.0);
        }
    }

    // Ordered panel taps.
    for (t_idx, tap) in graph.taps.iter().enumerate() {
        match &tap.kind {
            TapKind::Meter {
                global_id, signal, ..
            } => {
                let gname = &global_names[*global_id];
                let ev = ctx.operand_ref(*signal);
                let _ = writeln!(sample_code, "{gname} = {ev};");
            }
            TapKind::DisplayRing {
                display_decl_idx,
                buffer_id,
                length,
                signal,
            } => {
                if *length > 0 {
                    let off = program.buffers[*buffer_id].offset;
                    let ev = ctx.operand_ref(*signal);
                    let _ = writeln!(
                        sample_code,
                        "({off} + __fn_disp_{display_decl_idx}_pos)[0] = {ev};"
                    );
                    let _ = writeln!(
                        sample_code,
                        "__fn_disp_{display_decl_idx}_pos = (__fn_disp_{display_decl_idx}_pos + 1 >= {length}) ? 0 : (__fn_disp_{display_decl_idx}_pos + 1);"
                    );
                }
            }
            TapKind::DisplayIndexed {
                buffer_id,
                length,
                index,
                signal,
                ..
            } => {
                if *length > 0 {
                    let off = program.buffers[*buffer_id].offset;
                    let ei = ctx.operand_ref(*index);
                    let ev = ctx.operand_ref(*signal);
                    let elide = compiled
                        .tap_plans
                        .get(t_idx)
                        .map(|tp| tp.elide_bounds_check)
                        .unwrap_or(false);
                    if elide {
                        let _ = writeln!(sample_code, "({off} + __fn_trunc({ei}))[0] = {ev};");
                    } else {
                        let _ = writeln!(
                            sample_code,
                            "__fn_tidx = __fn_tap_idx({ei}, {length}); __fn_tidx >= 0 ? (({off} + __fn_tidx)[0] = {ev});"
                        );
                    }
                }
            }
            TapKind::DisplayFftMagnitude {
                size,
                hop,
                signal,
                smoothing,
                ..
            } => {
                let layout = &fft_layouts[&t_idx];
                let mask = *size - 1;
                let ev = ctx.operand_ref(*signal);
                let es = ctx.operand_ref(*smoothing);
                let _ = writeln!(
                    sample_code,
                    "({} + __fn_fft_{t_idx}_wpos)[0] = {ev};",
                    layout.ring_off
                );
                let _ = writeln!(
                    sample_code,
                    "__fn_fft_{t_idx}_wpos = ((__fn_fft_{t_idx}_wpos + 1) | 0) & {mask};"
                );
                let _ = writeln!(sample_code, "__fn_fft_{t_idx}_cnt -= 1;");
                let _ = writeln!(
                    sample_code,
                    "(0 >= __fn_fft_{t_idx}_cnt) ? ( __fn_fft_{t_idx}_cnt = {hop}; __fn_fft_run_{t_idx}({es}); );"
                );
            }
        }
    }

    // Compute all outputs into temporaries before committing feedback state or writing `spl0..splN`.
    for (ch, &out_id) in graph.outputs.iter().enumerate() {
        let ev = ctx.operand_ref(out_id);
        let _ = writeln!(sample_code, "__fn_out_{ch} = {ev};");
    }
    if let Some((gr_sid, _)) = graph.report.gain_reduction_db {
        let ev = ctx.operand_ref(gr_sid);
        let _ = writeln!(sample_code, "ext_gr_meter = {ev};");
    }

    // Simultaneous causal feedback state commit.
    for rg in &graph.rec_groups {
        for lane in 0..rg.width {
            let _ = writeln!(
                sample_code,
                "__fn_rec_{}_{lane} = __fn_nr_{}_{lane};",
                rg.id.0, rg.id.0
            );
        }
    }

    for ch in 0..graph.outputs.len() {
        let _ = writeln!(sample_code, "spl{ch} = __fn_out_{ch};");
    }

    JsfxFunctionalSections {
        init_code,
        slider_code,
        block_code,
        sample_code,
        mem_base: base_mem,
        mem_used: cursor.saturating_sub(base_mem),
    }
}

struct JsfxCtx<'a> {
    program: &'a Program,
    graph: &'a SignalGraph,
    cached_nodes: &'a HashSet<SigId>,
    table_offsets: &'a [u64],
    table_node_elide: &'a HashMap<SigId, bool>,
    delay_mem_layout: &'a HashMap<SigId, (u64, usize, usize)>,
    asset_mem_offsets: &'a HashMap<usize, u64>,
    midi_usage: &'a MidiUsage,
    midi_layout: &'a JsfxMidiLayout,
}

impl<'a> JsfxCtx<'a> {
    fn operand_ref(&self, id: SigId) -> String {
        if self.cached_nodes.contains(&id) {
            return format!("__fn_c_{}", id.0);
        }
        match self.graph.node(id) {
            SigNode::Const(v) => jsfx_f64(*v),
            SigNode::Input(ch) => format!("__fn_in_{ch}"),
            SigNode::Slider(idx) => format!("slider{}", self.program.sliders[*idx].number),
            SigNode::Host(hv) => hv.jsfx_name().to_string(),
            SigNode::Midi(sig) => self.midi_layout.signal_expr(*sig, self.midi_usage),
            SigNode::RecPrev { group, lane } => format!("__fn_rec_{}_{lane}", group.0),
            _ => format!("__fn_v_{}", id.0),
        }
    }

    fn emit_node_expr(&self, id: SigId) -> String {
        match self.graph.node(id) {
            SigNode::Const(v) => jsfx_f64(*v),
            SigNode::Input(ch) => format!("__fn_in_{ch}"),
            SigNode::Slider(idx) => format!("slider{}", self.program.sliders[*idx].number),
            SigNode::Host(hv) => hv.jsfx_name().to_string(),
            SigNode::Midi(sig) => self.midi_layout.signal_expr(*sig, self.midi_usage),
            SigNode::RecPrev { group, lane } => format!("__fn_rec_{}_{lane}", group.0),
            SigNode::Unary(op, a) => emit_unary_jsfx(*op, &self.operand_ref(*a)),
            SigNode::Binary(op, a, b) => {
                emit_binary_jsfx(*op, &self.operand_ref(*a), &self.operand_ref(*b))
            }
            SigNode::Math1(f, a) => emit_math1_jsfx(*f, &self.operand_ref(*a)),
            SigNode::Math2(f, a, b) => {
                emit_math2_jsfx(*f, &self.operand_ref(*a), &self.operand_ref(*b))
            }
            SigNode::Select {
                cond,
                when_true,
                when_false,
            } => format!(
                "(__fn_truthy({}) ? ({}) : ({}))",
                self.operand_ref(*cond),
                self.operand_ref(*when_true),
                self.operand_ref(*when_false)
            ),
            SigNode::RdTable { table, index, .. } => {
                let off = self.table_offsets[*table];
                let size = self.graph.tables[*table].size;
                let ei = self.operand_ref(*index);
                let elide = self.table_node_elide.get(&id).copied().unwrap_or(false);
                if elide {
                    format!("({off} + __fn_trunc({ei}))[0]")
                } else {
                    format!(
                        "({off} + __fn_sat({ei}, {}))[0]",
                        size.saturating_sub(1)
                    )
                }
            }
            SigNode::AudioTable {
                asset,
                frame,
                channel,
                ..
            } => {
                let def = &self.program.audio_assets[*asset];
                if def.frames == 0 || def.channels == 0 {
                    "0".to_string()
                } else {
                    let base = self.asset_mem_offsets[asset];
                    let ef = self.operand_ref(*frame);
                    let ec = self.operand_ref(*channel);
                    format!(
                        "__fn_audio_read({base}, {}, {}, {ef}, {ec})",
                        def.frames, def.channels
                    )
                }
            }
            SigNode::TableIndex(_) => "__fn_ti".to_string(),
            SigNode::Delay { .. } => unreachable!(),
        }
    }

    fn emit_delay_stmt(
        &self,
        id: SigId,
        input_expr: &str,
        delay_expr: &str,
        dp: &DelayPlan,
        out: &mut String,
    ) {
        let nid = id.0;
        if let Some((rg, lane)) = dp.shared_rec {
            let _ = writeln!(out, "__fn_v_{nid} = __fn_rec_{}_{lane};", rg.0);
            return;
        }
        let idx_expr = if dp.elide_saturation {
            format!("__fn_trunc({delay_expr})")
        } else {
            format!("__fn_sat({delay_expr}, {})", dp.max_delay)
        };
        match dp.storage {
            DelayStorage::Zero => {
                let _ = writeln!(out, "__fn_v_{nid} = {input_expr};");
            }
            DelayStorage::Scalar1 => {
                let _ = writeln!(out, "__fn_din_{nid} = {input_expr};");
                let _ = writeln!(out, "__fn_dd_{nid} = {idx_expr};");
                let _ = writeln!(
                    out,
                    "__fn_v_{nid} = __fn_dd_{nid} == 0 ? __fn_din_{nid} : __fn_del_{nid};"
                );
                let _ = writeln!(out, "__fn_del_{nid} = __fn_din_{nid};");
            }
            DelayStorage::Scalar2 => {
                let _ = writeln!(out, "__fn_din_{nid} = {input_expr};");
                let _ = writeln!(out, "__fn_dd_{nid} = {idx_expr};");
                let _ = writeln!(
                    out,
                    "__fn_v_{nid} = __fn_dd_{nid} == 0 ? __fn_din_{nid} : (__fn_dd_{nid} == 1 ? __fn_del_{nid}_0 : __fn_del_{nid}_1);"
                );
                let _ = writeln!(
                    out,
                    "__fn_del_{nid}_1 = __fn_del_{nid}_0; __fn_del_{nid}_0 = __fn_din_{nid};"
                );
            }
            DelayStorage::ShiftArray(_) | DelayStorage::RingBuffer { .. } => {
                let (off, cap, mask) = self.delay_mem_layout[&id];
                let _ = writeln!(out, "__fn_din_{nid} = {input_expr};");
                let _ = writeln!(out, "__fn_dd_{nid} = {idx_expr};");
                let _ = writeln!(out, "({off} + __fn_del_{nid}_iota)[0] = __fn_din_{nid};");
                let _ = writeln!(
                    out,
                    "__fn_v_{nid} = ({off} + (((__fn_del_{nid}_iota - __fn_dd_{nid} + {cap})|0) & {mask}))[0];"
                );
                let _ = writeln!(
                    out,
                    "__fn_del_{nid}_iota = ((__fn_del_{nid}_iota + 1)|0) & {mask};"
                );
            }
        }
    }
}

fn emit_jsfx_table_init_expr(
    graph: &SignalGraph,
    id: SigId,
    memo: &mut HashMap<SigId, String>,
) -> String {
    if let Some(s) = memo.get(&id) {
        return s.clone();
    }
    let expr = match graph.node(id) {
        SigNode::Const(v) => jsfx_f64(*v),
        SigNode::TableIndex(_) => "__fn_ti".to_string(),
        SigNode::Host(hv) => hv.jsfx_name().to_string(),
        SigNode::Unary(op, a) => {
            let ea = emit_jsfx_table_init_expr(graph, *a, memo);
            emit_unary_jsfx(*op, &ea)
        }
        SigNode::Binary(op, a, b) => {
            let ea = emit_jsfx_table_init_expr(graph, *a, memo);
            let eb = emit_jsfx_table_init_expr(graph, *b, memo);
            emit_binary_jsfx(*op, &ea, &eb)
        }
        SigNode::Math1(f, a) => {
            let ea = emit_jsfx_table_init_expr(graph, *a, memo);
            emit_math1_jsfx(*f, &ea)
        }
        SigNode::Math2(f, a, b) => {
            let ea = emit_jsfx_table_init_expr(graph, *a, memo);
            let eb = emit_jsfx_table_init_expr(graph, *b, memo);
            emit_math2_jsfx(*f, &ea, &eb)
        }
        SigNode::Select {
            cond,
            when_true,
            when_false,
        } => {
            let ec = emit_jsfx_table_init_expr(graph, *cond, memo);
            let et = emit_jsfx_table_init_expr(graph, *when_true, memo);
            let ef = emit_jsfx_table_init_expr(graph, *when_false, memo);
            format!("(__fn_truthy({ec}) ? ({et}) : ({ef}))")
        }
        _ => "0".to_string(),
    };
    memo.insert(id, expr.clone());
    expr
}

fn jsfx_f64(v: f64) -> String {
    if v.is_nan() {
        return "(exp(1000) - exp(1000))".to_string();
    }
    if v.is_infinite() {
        return if v.is_sign_positive() {
            "exp(1000)".to_string()
        } else {
            "(-exp(1000))".to_string()
        };
    }
    if v == 0.0 {
        return if v.is_sign_negative() {
            "(-0.0)".to_string()
        } else {
            "0".to_string()
        };
    }
    let abs = v.abs();
    if (1e-12..1e15).contains(&abs) {
        // Rust's shortest round-trippable decimal representation (no scientific `e` notation).
        return format!("{v}");
    }
    // Outside `[1e-12, 1e15)`, decompose into exact IEEE-754 integer mantissa * 2^exp
    // (EEL2 rejects `e`/`E` scientific literals, while `pow(2, k)` is exact for integer `k`).
    let bits = v.to_bits();
    let sign = if (bits >> 63) != 0 { "-" } else { "" };
    let exp_bits = ((bits >> 52) & 0x7ff) as i32;
    let frac = bits & ((1u64 << 52) - 1);
    let (mut mant, mut exp) = if exp_bits == 0 {
        (frac, -1074i32)
    } else {
        ((1u64 << 52) | frac, exp_bits - 1023 - 52)
    };
    while mant != 0 && (mant & 1) == 0 {
        mant >>= 1;
        exp += 1;
    }
    if exp == 0 {
        format!("{sign}{mant}")
    } else if exp < -1000 {
        let rem = exp + 512;
        format!("({sign}{mant} * pow(2, -512) * pow(2, {rem}))")
    } else {
        format!("({sign}{mant} * pow(2, {exp}))")
    }
}

fn emit_unary_jsfx(op: UnaryOp, a: &str) -> String {
    match op {
        UnaryOp::Neg => format!("(-({a}))"),
        UnaryOp::Not => format!("(__fn_truthy({a}) ? 0 : 1)"),
        UnaryOp::BitNot => format!("(~({a}|0))"),
    }
}

fn emit_binary_jsfx(op: BinaryOp, a: &str, b: &str) -> String {
    match op {
        BinaryOp::Add => format!("(({a}) + ({b}))"),
        BinaryOp::Sub => format!("(({a}) - ({b}))"),
        BinaryOp::Mul => format!("(({a}) * ({b}))"),
        BinaryOp::Div => format!("__fn_div({a}, {b})"),
        BinaryOp::Mod => format!("__fn_rem({a}, {b})"),
        BinaryOp::Pow => format!("pow({a}, {b})"),
        BinaryOp::Eq => format!("(((({a}) >= ({b})) && (({b}) >= ({a}))) ? 1 : 0)"),
        BinaryOp::Ne => format!("(((({a}) >= ({b})) && (({b}) >= ({a}))) ? 0 : 1)"),
        BinaryOp::Lt => format!("((({b}) > ({a})) ? 1 : 0)"),
        BinaryOp::Le => format!("((({b}) >= ({a})) ? 1 : 0)"),
        BinaryOp::Gt => format!("((({a}) > ({b})) ? 1 : 0)"),
        BinaryOp::Ge => format!("((({a}) >= ({b})) ? 1 : 0)"),
        BinaryOp::BitAnd => format!("((({a})|0) & (({b})|0))"),
        BinaryOp::BitOr => format!("((({a})|0) | (({b})|0))"),
        BinaryOp::BitXor => format!("((({a})|0) ~ (({b})|0))"),
        BinaryOp::Shl => format!("__fn_bit_shl({a}, {b})"),
        BinaryOp::Shr => format!("__fn_bit_shr({a}, {b})"),
    }
}

fn emit_math1_jsfx(f: MathFn1, a: &str) -> String {
    match f {
        MathFn1::Sin => format!("sin({a})"),
        MathFn1::Cos => format!("cos({a})"),
        MathFn1::Tan => format!("tan({a})"),
        MathFn1::Asin => format!("asin({a})"),
        MathFn1::Acos => format!("acos({a})"),
        MathFn1::Atan => format!("atan({a})"),
        MathFn1::Sqrt => format!("__fn_sqrt({a})"),
        MathFn1::Exp => format!("exp({a})"),
        MathFn1::Log => format!("__fn_ln({a})"),
        MathFn1::Log10 => format!("__fn_log10({a})"),
        MathFn1::Log2 => format!("__fn_log2({a})"),
        MathFn1::Abs => format!("abs({a})"),
        MathFn1::Sign => format!("__fn_sign({a})"),
        MathFn1::Floor => format!("floor({a})"),
        MathFn1::Ceil => format!("ceil({a})"),
        MathFn1::Round => format!("__fn_round({a})"),
        MathFn1::Trunc => format!("__fn_trunc({a})"),
        MathFn1::InvSqrt => format!("__fn_invsqrt({a})"),
        MathFn1::Sqr => format!("sqr({a})"),
    }
}

fn emit_math2_jsfx(f: MathFn2, a: &str, b: &str) -> String {
    match f {
        MathFn2::Atan2 => format!("atan2({a}, {b})"),
        MathFn2::Pow => format!("pow({a}, {b})"),
        MathFn2::Min => format!("__fn_min({a}, {b})"),
        MathFn2::Max => format!("__fn_max({a}, {b})"),
    }
}

fn emit_jsfx_midi_init(
    mu: &MidiUsage,
    ml: &JsfxMidiLayout,
    chained_from_use_midi: bool,
    out: &mut String,
) {
    if mu.is_empty() {
        return;
    }

    // CC slot lookup helper
    if !mu.used_ccs.is_empty() {
        out.push_str("function __fn_midi_cc_slot(cc) (\n");
        for (slot, &cc) in mu.used_ccs.iter().enumerate() {
            let _ = writeln!(out, "  ((cc >= {cc}) && ({cc} >= cc)) ? {slot} :");
        }
        out.push_str("  -1;\n);\n");
    }

    // Bounded age compaction helper (polyphonic allocator)
    if mu.poly_voice_count > 0 {
        let v = mu.poly_voice_count;
        let v_age = ml.v_age;
        let v_rank = ml.v_rank;
        let _ = write!(
            out,
            "function __fn_midi_next_age() local(i, j, r, ai, aj) (\n\
             \x20 __fn_m_age_seq += 1;\n\
             \x20 (__fn_m_age_seq >= 1000000000) ? (\n\
             \x20   i = 0;\n\
             \x20   loop({v},\n\
             \x20     r = 1;\n\
             \x20     ai = ({v_age} + i)[0];\n\
             \x20     j = 0;\n\
             \x20     loop({v},\n\
             \x20       aj = ({v_age} + j)[0];\n\
             \x20       ((ai > aj) || ((ai >= aj) && (aj >= ai) && (i > j))) ? ( r += 1; );\n\
             \x20       j += 1;\n\
             \x20     );\n\
             \x20     ({v_rank} + i)[0] = r;\n\
             \x20     i += 1;\n\
             \x20   );\n\
             \x20   i = 0;\n\
             \x20   loop({v},\n\
             \x20     ({v_age} + i)[0] = ({v_rank} + i)[0];\n\
             \x20     i += 1;\n\
             \x20   );\n\
             \x20   __fn_m_age_seq = {v} + 1;\n\
             \x20 );\n\
             \x20 __fn_m_age_seq;\n\
             );\n"
        );
    }

    // Release / panic predicate
    out.push_str(
        "function __fn_midi_is_rel_or_panic(st, d1, d2) (\n\
         \x20 ((st >= 128) && (128 >= st))\n\
         \x20 || (((st >= 144) && (144 >= st)) && (0 >= d2))\n\
         \x20 || (((st >= 176) && (176 >= st)) && (((d1 >= 120) && (120 >= d1)) || ((d1 >= 123) && (123 >= d1))));\n\
         );\n",
    );

    // Priority queue admission
    let q_off = ml.q_off;
    let q_st = ml.q_st;
    let q_d1 = ml.q_d1;
    let q_d2 = ml.q_d2;
    let ov_rel = ml.ov_rel;
    let cc_slot_expr = if mu.used_ccs.is_empty() {
        "-1"
    } else {
        "(((st >= 176) && (176 >= st)) ? __fn_midi_cc_slot(d1) : -1)"
    };
    let uses_notes = if mu.uses_notes() { 1 } else { 0 };
    let uses_bend = if mu.uses_bend { 1 } else { 0 };
    let uses_at = if mu.uses_aftertouch { 1 } else { 0 };
    let _ = write!(
        out,
        "function __fn_midi_admit(off, m1, m2, m3) local(st, d1, d2, is_on, is_off, is_pan, ccs, rel, ev, idx, k) (\n\
         \x20 st = (m1 | 0) & 240;\n\
         \x20 d1 = (m2 | 0) & 127;\n\
         \x20 d2 = (m3 | 0) & 127;\n\
         \x20 is_on = ((st >= 144) && (144 >= st)) && (d2 > 0);\n\
         \x20 is_off = ((st >= 128) && (128 >= st)) || (((st >= 144) && (144 >= st)) && (0 >= d2));\n\
         \x20 is_pan = ((st >= 176) && (176 >= st)) && (((d1 >= 120) && (120 >= d1)) || ((d1 >= 123) && (123 >= d1)));\n\
         \x20 ccs = {cc_slot_expr};\n\
         \x20 ((((is_on || is_off || is_pan) && {uses_notes}) || (((st >= 224) && (224 >= st)) && {uses_bend}) || (((st >= 208) && (208 >= st)) && {uses_at}) || (ccs >= 0))) ? (\n\
         \x20   rel = is_off || is_pan;\n\
         \x20   (256 > __fn_m_qlen) ? (\n\
         \x20     ({q_off} + __fn_m_qlen)[0] = off;\n\
         \x20     ({q_st} + __fn_m_qlen)[0] = st;\n\
         \x20     ({q_d1} + __fn_m_qlen)[0] = d1;\n\
         \x20     ({q_d2} + __fn_m_qlen)[0] = d2;\n\
         \x20     __fn_m_qlen += 1;\n\
         \x20   ) : (\n\
         \x20     rel ? (\n\
         \x20       ev = -1;\n\
         \x20       idx = 255;\n\
         \x20       loop(256,\n\
         \x20         (0 > ev) ? (\n\
         \x20           (!__fn_midi_is_rel_or_panic(({q_st} + idx)[0], ({q_d1} + idx)[0], ({q_d2} + idx)[0])) ? (\n\
         \x20             ev = idx;\n\
         \x20           );\n\
         \x20         );\n\
         \x20         idx -= 1;\n\
         \x20       );\n\
         \x20       (ev >= 0) ? (\n\
         \x20         k = ev;\n\
         \x20         loop(255 - ev,\n\
         \x20           ({q_off} + k)[0] = ({q_off} + k + 1)[0];\n\
         \x20           ({q_st} + k)[0] = ({q_st} + k + 1)[0];\n\
         \x20           ({q_d1} + k)[0] = ({q_d1} + k + 1)[0];\n\
         \x20           ({q_d2} + k)[0] = ({q_d2} + k + 1)[0];\n\
         \x20           k += 1;\n\
         \x20         );\n\
         \x20         ({q_off} + 255)[0] = off;\n\
         \x20         ({q_st} + 255)[0] = st;\n\
         \x20         ({q_d1} + 255)[0] = d1;\n\
         \x20         ({q_d2} + 255)[0] = d2;\n\
         \x20       ) : (\n\
         \x20         is_off ? ( ({ov_rel} + d1)[0] = 1; );\n\
         \x20         is_pan ? ( __fn_m_ov_panic = 1; );\n"
    );
    if !mu.used_ccs.is_empty() {
        let ov_has = ml.ov_cc_has;
        let ov_val = ml.ov_cc_val;
        let _ = write!(
            out,
            "          (ccs >= 0) ? (\n\
             \x20           ({ov_has} + ccs)[0] = 1;\n\
             \x20           ({ov_val} + ccs)[0] = d2 / 127;\n\
             \x20         );\n"
        );
    }
    out.push_str(
        "        );\n\
         \x20     );\n\
         \x20   );\n\
         \x20 );\n\
         \x20 0;\n\
         );\n",
    );

    // Note-off & panic helpers
    if mu.uses_notes() {
        out.push_str("function __fn_midi_note_off(d1) local(w, r, sn, tn, tv, v, vn) (\n");
        if mu.uses_mono {
            let mn = ml.mono_note_stk;
            let mv = ml.mono_vel_stk;
            let _ = write!(
                out,
                "  w = 0;\n\
                 \x20 r = 0;\n\
                 \x20 loop(__fn_m_mstk_len,\n\
                 \x20   sn = ({mn} + r)[0];\n\
                 \x20   (!((sn >= d1) && (d1 >= sn))) ? (\n\
                 \x20     ({mn} + w)[0] = sn;\n\
                 \x20     ({mv} + w)[0] = ({mv} + r)[0];\n\
                 \x20     w += 1;\n\
                 \x20   );\n\
                 \x20   r += 1;\n\
                 \x20 );\n\
                 \x20 __fn_m_mstk_len = w;\n\
                 \x20 (w > 0) ? (\n\
                 \x20   tn = ({mn} + w - 1)[0];\n\
                 \x20   tv = ({mv} + w - 1)[0];\n\
                 \x20   __fn_m_gate = 1;\n\
                 \x20   __fn_m_note = tn;\n\
                 \x20   __fn_m_freq = 440 * pow(2, (tn - 69) / 12);\n\
                 \x20   __fn_m_vel = tv / 127;\n\
                 \x20 ) : (\n\
                 \x20   __fn_m_gate = 0;\n\
                 \x20 );\n"
            );
        }
        if mu.poly_voice_count > 0 {
            let vc = mu.poly_voice_count;
            let vg = ml.v_gate;
            let vn = ml.v_note;
            let va = ml.v_age;
            let _ = write!(
                out,
                "  v = 0;\n\
                 \x20 loop({vc},\n\
                 \x20   vn = ({vn} + v)[0];\n\
                 \x20   ((({vg} + v)[0] > 0.5) && (vn >= d1) && (d1 >= vn)) ? (\n\
                 \x20     ({vg} + v)[0] = 0;\n\
                 \x20     ({va} + v)[0] = __fn_midi_next_age();\n\
                 \x20   );\n\
                 \x20   v += 1;\n\
                 \x20 );\n"
            );
        }
        out.push_str("  0;\n);\n");

        out.push_str("function __fn_midi_panic() local(v) (\n");
        if mu.uses_mono {
            out.push_str("  __fn_m_mstk_len = 0;\n  __fn_m_gate = 0;\n");
        }
        if mu.poly_voice_count > 0 {
            let vc = mu.poly_voice_count;
            let vg = ml.v_gate;
            let va = ml.v_age;
            let _ = write!(
                out,
                "  v = 0;\n\
                 \x20 loop({vc},\n\
                 \x20   (({vg} + v)[0] > 0.5) ? (\n\
                 \x20     ({vg} + v)[0] = 0;\n\
                 \x20     ({va} + v)[0] = __fn_midi_next_age();\n\
                 \x20   );\n\
                 \x20   v += 1;\n\
                 \x20 );\n"
            );
        }
        out.push_str("  0;\n);\n");
    }

    // Event dispatch helper
    out.push_str(
        "function __fn_midi_apply(st, d1, d2) local(freq, vel, w, r, sn, chosen, best_age, v, vn, va, ccs) (\n",
    );
    if mu.uses_notes() {
        out.push_str("  (((st >= 144) && (144 >= st)) && (d2 > 0)) ? (\n");
        out.push_str("    freq = 440 * pow(2, (d1 - 69) / 12);\n");
        out.push_str("    vel = d2 / 127;\n");
        if mu.uses_mono {
            let mn = ml.mono_note_stk;
            let mv = ml.mono_vel_stk;
            let _ = write!(
                out,
                "    w = 0;\n\
                 \x20   r = 0;\n\
                 \x20   loop(__fn_m_mstk_len,\n\
                 \x20     sn = ({mn} + r)[0];\n\
                 \x20     (!((sn >= d1) && (d1 >= sn))) ? (\n\
                 \x20       ({mn} + w)[0] = sn;\n\
                 \x20       ({mv} + w)[0] = ({mv} + r)[0];\n\
                 \x20       w += 1;\n\
                 \x20     );\n\
                 \x20     r += 1;\n\
                 \x20   );\n\
                 \x20   (128 > w) ? (\n\
                 \x20     ({mn} + w)[0] = d1;\n\
                 \x20     ({mv} + w)[0] = d2;\n\
                 \x20     w += 1;\n\
                 \x20   );\n\
                 \x20   __fn_m_mstk_len = w;\n\
                 \x20   __fn_m_gate = 1;\n\
                 \x20   __fn_m_note = d1;\n\
                 \x20   __fn_m_freq = freq;\n\
                 \x20   __fn_m_vel = vel;\n\
                 \x20   __fn_m_trig = 1;\n"
            );
        }
        if mu.poly_voice_count > 0 {
            let vc = mu.poly_voice_count;
            let vg = ml.v_gate;
            let vn = ml.v_note;
            let vf = ml.v_freq;
            let vv = ml.v_vel;
            let vt = ml.v_trig;
            let va = ml.v_age;
            let _ = write!(
                out,
                "    chosen = -1;\n\
                 \x20   v = 0;\n\
                 \x20   loop({vc},\n\
                 \x20     (0 > chosen) ? (\n\
                 \x20       vn = ({vn} + v)[0];\n\
                 \x20       ((({vg} + v)[0] > 0.5) && (vn >= d1) && (d1 >= vn)) ? ( chosen = v; );\n\
                 \x20     );\n\
                 \x20     v += 1;\n\
                 \x20   );\n\
                 \x20   (0 > chosen) ? (\n\
                 \x20     best_age = 1000000000000;\n\
                 \x20     v = 0;\n\
                 \x20     loop({vc},\n\
                 \x20       va = ({va} + v)[0];\n\
                 \x20       ((0.5 >= ({vg} + v)[0]) && (best_age > va)) ? ( best_age = va; chosen = v; );\n\
                 \x20       v += 1;\n\
                 \x20     );\n\
                 \x20   );\n\
                 \x20   (0 > chosen) ? (\n\
                 \x20     best_age = 1000000000000;\n\
                 \x20     v = 0;\n\
                 \x20     loop({vc},\n\
                 \x20       va = ({va} + v)[0];\n\
                 \x20       (best_age > va) ? ( best_age = va; chosen = v; );\n\
                 \x20       v += 1;\n\
                 \x20     );\n\
                 \x20   );\n\
                 \x20   ({vg} + chosen)[0] = 1;\n\
                 \x20   ({vn} + chosen)[0] = d1;\n\
                 \x20   ({vf} + chosen)[0] = freq;\n\
                 \x20   ({vv} + chosen)[0] = vel;\n\
                 \x20   ({vt} + chosen)[0] = 1;\n\
                 \x20   ({va} + chosen)[0] = __fn_midi_next_age();\n"
            );
        }
        out.push_str(
            "  ) : (((st >= 128) && (128 >= st)) || (((st >= 144) && (144 >= st)) && (0 >= d2))) ? (\n\
             \x20   __fn_midi_note_off(d1);\n\
             \x20 ) : ",
        );
    } else {
        out.push_str("  ");
    }
    if mu.uses_bend {
        out.push_str(
            "((st >= 224) && (224 >= st)) ? (\n\
             \x20   __fn_m_bend = (((d2 * 128) + d1) - 8192) / 8192;\n\
             \x20 ) : ",
        );
    }
    if mu.uses_aftertouch {
        out.push_str(
            "((st >= 208) && (208 >= st)) ? (\n\
             \x20   __fn_m_at = d1 / 127;\n\
             \x20 ) : ",
        );
    }
    if !mu.used_ccs.is_empty() || mu.uses_notes() {
        out.push_str("((st >= 176) && (176 >= st)) ? (\n");
        if !mu.used_ccs.is_empty() {
            let cv = ml.cc_val;
            let _ = write!(
                out,
                "    ccs = __fn_midi_cc_slot(d1);\n\
                 \x20   (ccs >= 0) ? ( ({cv} + ccs)[0] = d2 / 127; );\n"
            );
        }
        if mu.uses_notes() {
            out.push_str(
                "    (((d1 >= 120) && (120 >= d1)) || ((d1 >= 123) && (123 >= d1))) ? ( __fn_midi_panic(); );\n",
            );
        }
        out.push_str("  ) : 0;\n");
    } else {
        out.push_str("0;\n");
    }
    out.push_str("  0;\n);\n");

    // Overflow flush helper
    out.push_str("function __fn_midi_flush_overflow() local(p, s) (\n");
    if mu.uses_notes() {
        let _ = write!(
            out,
            "  p = 0;\n\
             \x20 loop(128,\n\
             \x20   (({ov_rel} + p)[0] > 0.5) ? (\n\
             \x20     ({ov_rel} + p)[0] = 0;\n\
             \x20     __fn_midi_note_off(p);\n\
             \x20   );\n\
             \x20   p += 1;\n\
             \x20 );\n\
             \x20 (__fn_m_ov_panic > 0.5) ? (\n\
             \x20   __fn_m_ov_panic = 0;\n\
             \x20   __fn_midi_panic();\n\
             \x20 );\n"
        );
    }
    if !mu.used_ccs.is_empty() {
        let k = mu.used_ccs.len();
        let cv = ml.cc_val;
        let ov_has = ml.ov_cc_has;
        let ov_val = ml.ov_cc_val;
        let _ = write!(
            out,
            "  s = 0;\n\
             \x20 loop({k},\n\
             \x20   (({ov_has} + s)[0] > 0.5) ? (\n\
             \x20     ({ov_has} + s)[0] = 0;\n\
             \x20     ({cv} + s)[0] = ({ov_val} + s)[0];\n\
             \x20   );\n\
             \x20   s += 1;\n\
             \x20 );\n"
        );
    }
    out.push_str("  0;\n);\n");

    // `@block` entry helper(s)
    let clear_ov_cc = if !mu.used_ccs.is_empty() {
        format!("  memset({}, 0, {});\n", ml.ov_cc_has, mu.used_ccs.len())
    } else {
        String::new()
    };
    if chained_from_use_midi {
        let _ = write!(
            out,
            "function __fn_midi_prepare_block() (\n\
             \x20 __fn_m_qlen = 0;\n\
             \x20 __fn_m_ov_panic = 0;\n\
             \x20 memset({ov_rel}, 0, 128);\n\
             {clear_ov_cc}\
             \x20 0;\n\
             );\n\
             function __fn_midi_finalize_block() local(max_off, i, j, ko, ks, kd1, kd2, o) (\n"
        );
    } else {
        let _ = write!(
            out,
            "function __fn_midi_begin_block() local(mo, m1, m2, m3, max_off, i, j, ko, ks, kd1, kd2, o) (\n\
             \x20 __fn_m_qlen = 0;\n\
             \x20 __fn_m_ov_panic = 0;\n\
             \x20 memset({ov_rel}, 0, 128);\n\
             {clear_ov_cc}\
             \x20 while (midirecv(mo, m1, m2, m3)) (\n\
             \x20   __fn_midi_admit(mo, m1, m2, m3);\n\
             \x20 );\n"
        );
    }
    let _ = write!(
        out,
        "  max_off = (samplesblock > 1) ? (floor(samplesblock) - 1) : 0;\n\
         \x20 i = 0;\n\
         \x20 loop(__fn_m_qlen,\n\
         \x20   o = floor(({q_off} + i)[0]);\n\
         \x20   (0 > o) ? ( o = 0; );\n\
         \x20   (o > max_off) ? ( o = max_off; );\n\
         \x20   ({q_off} + i)[0] = o;\n\
         \x20   i += 1;\n\
         \x20 );\n\
         \x20 i = 1;\n\
         \x20 while (__fn_m_qlen > i) (\n\
         \x20   ko = ({q_off} + i)[0];\n\
         \x20   ks = ({q_st} + i)[0];\n\
         \x20   kd1 = ({q_d1} + i)[0];\n\
         \x20   kd2 = ({q_d2} + i)[0];\n\
         \x20   j = i;\n\
         \x20   while ((j > 0) && (({q_off} + j - 1)[0] > ko)) (\n\
         \x20     ({q_off} + j)[0] = ({q_off} + j - 1)[0];\n\
         \x20     ({q_st} + j)[0] = ({q_st} + j - 1)[0];\n\
         \x20     ({q_d1} + j)[0] = ({q_d1} + j - 1)[0];\n\
         \x20     ({q_d2} + j)[0] = ({q_d2} + j - 1)[0];\n\
         \x20     j -= 1;\n\
         \x20   );\n\
         \x20   ({q_off} + j)[0] = ko;\n\
         \x20   ({q_st} + j)[0] = ks;\n\
         \x20   ({q_d1} + j)[0] = kd1;\n\
         \x20   ({q_d2} + j)[0] = kd2;\n\
         \x20   i += 1;\n\
         \x20 );\n\
         \x20 __fn_m_cursor = 0;\n\
         \x20 __fn_m_spos = 0;\n\
         \x20 __fn_m_blen = (samplesblock > 0) ? floor(samplesblock) : 0;\n\
         \x20 __fn_m_ov_flushed = 0;\n\
         \x20 (0 >= __fn_m_blen) ? (\n\
         \x20   while (__fn_m_qlen > __fn_m_cursor) (\n\
         \x20     __fn_midi_apply(({q_st} + __fn_m_cursor)[0], ({q_d1} + __fn_m_cursor)[0], ({q_d2} + __fn_m_cursor)[0]);\n\
         \x20     __fn_m_cursor += 1;\n\
         \x20   );\n\
         \x20   __fn_midi_flush_overflow();\n\
         \x20   __fn_m_ov_flushed = 1;\n\
         \x20 );\n\
         \x20 0;\n\
         );\n"
    );

    // Per-sample advance helper
    out.push_str("function __fn_midi_advance() (\n");
    if mu.uses_mono {
        out.push_str("  __fn_m_trig = 0;\n");
    }
    if mu.poly_voice_count > 0 {
        let _ = writeln!(out, "  memset({}, 0, {});", ml.v_trig, mu.poly_voice_count);
    }
    let _ = write!(
        out,
        "  while ((__fn_m_qlen > __fn_m_cursor) && (__fn_m_spos >= ({q_off} + __fn_m_cursor)[0])) (\n\
         \x20   __fn_midi_apply(({q_st} + __fn_m_cursor)[0], ({q_d1} + __fn_m_cursor)[0], ({q_d2} + __fn_m_cursor)[0]);\n\
         \x20   __fn_m_cursor += 1;\n\
         \x20 );\n\
         \x20 ((0.5 > __fn_m_ov_flushed) && (__fn_m_cursor >= __fn_m_qlen) && ((__fn_m_spos + 1) >= __fn_m_blen)) ? (\n\
         \x20   __fn_midi_flush_overflow();\n\
         \x20   __fn_m_ov_flushed = 1;\n\
         \x20 );\n\
         \x20 __fn_m_spos += 1;\n\
         \x20 0;\n\
         );\n"
    );

    // `@init` state initialization
    out.push_str("__fn_m_qlen = 0;\n__fn_m_cursor = 0;\n__fn_m_spos = 0;\n__fn_m_blen = 0;\n__fn_m_ov_panic = 0;\n__fn_m_ov_flushed = 0;\n");
    let _ = writeln!(out, "memset({}, 0, 128);", ml.ov_rel);
    if mu.uses_mono {
        out.push_str("__fn_m_mstk_len = 0;\n__fn_m_gate = 0;\n__fn_m_note = 60;\n__fn_m_freq = 261.6255653005986;\n__fn_m_vel = 0;\n__fn_m_trig = 0;\n");
    }
    if mu.uses_bend {
        out.push_str("__fn_m_bend = 0;\n");
    }
    if mu.uses_aftertouch {
        out.push_str("__fn_m_at = 0;\n");
    }
    if !mu.used_ccs.is_empty() {
        let k = mu.used_ccs.len();
        let _ = writeln!(out, "memset({}, 0, {});", ml.cc_val, 3 * k);
    }
    if mu.poly_voice_count > 0 {
        let vc = mu.poly_voice_count;
        let _ = writeln!(out, "memset({}, 0, {vc});", ml.v_gate);
        let _ = writeln!(out, "memset({}, 60, {vc});", ml.v_note);
        let _ = writeln!(out, "memset({}, 261.6255653005986, {vc});", ml.v_freq);
        let _ = writeln!(out, "memset({}, 0, {vc});", ml.v_vel);
        let _ = writeln!(out, "memset({}, 0, {vc});", ml.v_trig);
        let _ = writeln!(out, "memset({}, 0, {vc});", ml.v_age);
        out.push_str("__fn_m_age_seq = 0;\n");
    }
}
