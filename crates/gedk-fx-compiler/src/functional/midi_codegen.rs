//! JSFX (EEL2) and Native Rust code generation for pure-functional `useMidi` processors
//! (#479 / Spike #498).

use std::fmt::Write as _;

use crate::ir::Program;
use crate::native_dsp::{DspProbes, NativeParamMeta, RUST_DSP_HEADER_MARKER};
use crate::rust_target::f64_lit;
use crate::VERSION;

use super::midi::{
    FunctionalMidiProgram, MIDI_SCRATCH_BYTES, MidiBinaryOp, MidiEventField, MidiEventValue,
    MidiExpr, MidiHostField, MidiKindTag, MidiMathFn, MidiStmt, MidiUnaryOp,
};

/// Total JSFX memory slots reserved for `useMidi`:
/// - `512` slots: dedicated `midirecv_buf` scratch buffer (`__um_in_buf`, preserved across fan-out)
/// - `4` slots: short MIDI 1.0 output staging buffer (`__um_out_buf`)
/// - `256` slots: active-note tracker table (`__um_trk`, packed `ch*128 + note + 1 + pending*4096`)
/// - `2` slots: sustain pedal tracking bitmasks (`sustain_held`, `pending_sustain_clear`)
pub const JSFX_USE_MIDI_MEM_SLOTS: u64 = (MIDI_SCRATCH_BYTES as u64) + 4 + 256 + 2;

// ===========================================================================
// JSFX (EEL2) Codegen for `useMidi`
// ===========================================================================

/// Emits `(init_code, block_code)` for a `useMidi` processor targeting REAPER JSFX (`--target jsfx`).
///
/// When `feed_dsp_midi` is `true`, each emitted MIDI 1.0 short message is forwarded BOTH to the host
/// via `midisend_buf` AND to `useDsp`'s `__fn_midi_admit(off, st, d1, d2)` in the same `@block`.
pub fn emit_jsfx_use_midi(
    program: &Program,
    midi: &FunctionalMidiProgram,
    mem_base: u64,
    feed_dsp_midi: bool,
) -> (String, String) {
    let in_buf = mem_base;
    let out_buf = mem_base + (MIDI_SCRATCH_BYTES as u64);
    let trk_base = out_buf + 4;
    let sus_base = trk_base + 256;

    let mut init = String::new();

    // Piecewise Min-Center-Max 7-bit & 14-bit EEL2 codecs (Spike #498 §5).
    // Uses only `>` / `>=` for x86-64 SSE NaN safety.
    let _ = write!(
        init,
        "// functional useMidi memory: slots {mem_base} to {}\n\
         function __um_clamp(x, lo, hi) ( (lo > x) ? lo : ((x > hi) ? hi : x); );\n\
         function __um_round(x) ( ((x >= 0) || (0 > x)) ? ((x >= 0) ? floor(x + 0.5) : ceil(x - 0.5)) : 0; );\n\
         function __um_trunc(x) ( ((x >= 0) || (0 > x)) ? ((x >= 0) ? floor(x) : ceil(x)) : 0; );\n\
         function __um_dec7(v) ( (64 >= v) ? (v / 128) : (0.5 + (v - 64) / 126); );\n\
         function __um_enc7(x) local(c) (\n\
           c = (x >= 0) ? ((x > 1) ? 1 : x) : 0;\n\
           (0.5 >= c) ? __um_clamp(__um_round(c * 128), 0, 64) : __um_clamp(64 + __um_round((c - 0.5) * 126), 64, 127);\n\
         );\n\
         function __um_enc_on_vel7(x) local(v) ( v = __um_enc7(x); (1 > v) ? 1 : v; );\n\
         function __um_dec14(v) ( (8192 >= v) ? ((v - 8192) / 8192) : ((v - 8192) / 8191); );\n\
         function __um_enc14(x) local(c) (\n\
           c = (x >= -1) ? ((x > 1) ? 1 : x) : -1;\n\
           (0 >= c) ? __um_clamp(8192 + __um_round(c * 8192), 0, 8192) : __um_clamp(8192 + __um_round(c * 8191), 8192, 16383);\n\
         );\n",
        mem_base + JSFX_USE_MIDI_MEM_SLOTS - 1
    );

    // 256-entry active-note + 16-channel sustain tracker with deferred `midisend_buf == 0` recovery.
    // Slot encoding: 0 = empty; else (1 + ch*128 + note + (pending ? 4096 : 0)).
    // Note: max active key is `1 + 15*128 + 127 = 2048`, so pending stride `4096` is strictly disjoint.
    let _ = write!(
        init,
        "function __um_trk_mark_all() local(i, v) (\n\
           i = 0;\n\
           loop(256,\n\
             v = ({trk_base} + i)[0];\n\
             ((v > 0.5) && (4096 > v)) ? ( ({trk_base} + i)[0] = v + 4096; );\n\
             i += 1;\n\
           );\n\
           ({sus_base} + 1)[0] = ({sus_base} + 1)[0] | ({sus_base})[0];\n\
           0;\n\
         );\n\
         function __um_trk_can_admit(ch, note) local(i, v, key, ok) (\n\
           key = 1 + (ch & 15) * 128 + (note & 127);\n\
           ok = 0;\n\
           i = 0;\n\
           loop(256,\n\
             v = ({trk_base} + i)[0];\n\
             (0.5 > v) ? ( ok = 1; ) : (\n\
               (v >= 4096) ? ( v -= 4096; );\n\
               ((v >= key) && (key >= v)) ? ( ok = 1; );\n\
             );\n\
             i += 1;\n\
           );\n\
           ok;\n\
         );\n\
         function __um_trk_note_on(ch, note) local(i, v, key, free_i, found) (\n\
           key = 1 + (ch & 15) * 128 + (note & 127);\n\
           free_i = -1;\n\
           found = 0;\n\
           i = 0;\n\
           loop(256,\n\
             v = ({trk_base} + i)[0];\n\
             (0.5 > v) ? (\n\
               (0 > free_i) ? ( free_i = i; );\n\
             ) : (\n\
               (v >= 4096) ? ( v -= 4096; );\n\
               ((v >= key) && (key >= v)) ? ( ({trk_base} + i)[0] = key; found = 1; );\n\
             );\n\
             i += 1;\n\
           );\n\
           ((0.5 > found) && (free_i >= 0)) ? ( ({trk_base} + free_i)[0] = key; );\n\
           0;\n\
         );\n\
         function __um_trk_note_off(ch, note) local(i, v, key) (\n\
           key = 1 + (ch & 15) * 128 + (note & 127);\n\
           i = 0;\n\
           loop(256,\n\
             v = ({trk_base} + i)[0];\n\
             (v > 0.5) ? (\n\
               (v >= 4096) ? ( v -= 4096; );\n\
               ((v >= key) && (key >= v)) ? ( ({trk_base} + i)[0] = 0; );\n\
             );\n\
             i += 1;\n\
           );\n\
           0;\n\
         );\n\
         function __um_trk_sustain(ch, held) local(bit) (\n\
           bit = 1 << (ch & 15);\n\
           (held > 0.5) ? (\n\
             ({sus_base})[0] = ({sus_base})[0] | bit;\n\
             ({sus_base} + 1)[0] = ({sus_base} + 1)[0] & (bit ~ -1);\n\
           ) : (\n\
             ({sus_base})[0] = ({sus_base})[0] & (bit ~ -1);\n\
             ({sus_base} + 1)[0] = ({sus_base} + 1)[0] & (bit ~ -1);\n\
           );\n\
           0;\n\
         );\n\
         function __um_flush_pending(off) local(ch, bit, mask, i, v, key, note, ok, cont) (\n\
           cont = 1;\n\
           mask = ({sus_base} + 1)[0];\n\
           (mask > 0.5) ? (\n\
             ch = 0;\n\
             loop(16,\n\
               bit = 1 << ch;\n\
               ((cont > 0.5) && ((mask & bit) > 0.5)) ? (\n\
                 ({out_buf})[0] = 176 | ch;\n\
                 ({out_buf} + 1)[0] = 64;\n\
                 ({out_buf} + 2)[0] = 0;\n\
                 ok = midisend_buf(off, {out_buf}, 3);\n\
                 (ok > 0.5) ? (\n\
                   ({sus_base} + 1)[0] = ({sus_base} + 1)[0] & (bit ~ -1);\n\
                   ({sus_base})[0] = ({sus_base})[0] & (bit ~ -1);\n\
                 ) : ( cont = 0; );\n\
               );\n\
               ch += 1;\n\
             );\n\
           );\n\
           i = 0;\n\
           loop(256,\n\
             v = ({trk_base} + i)[0];\n\
             ((cont > 0.5) && (v >= 4096)) ? (\n\
               key = v - 4096 - 1;\n\
               ch = floor(key / 128) & 15;\n\
               note = key & 127;\n\
               ({out_buf})[0] = 128 | ch;\n\
               ({out_buf} + 1)[0] = note;\n\
               ({out_buf} + 2)[0] = 0;\n\
               ok = midisend_buf(off, {out_buf}, 3);\n\
               (ok > 0.5) ? ( ({trk_base} + i)[0] = 0; ) : ( cont = 0; );\n\
             );\n\
             i += 1;\n\
           );\n\
           0;\n\
         );\n"
    );

    // Emit one MIDI event from the `__um_out_*` globals to `midisend_buf` (+ optional `useDsp` feed).
    let dsp_feed_3 = if feed_dsp_midi {
        "(ok > 0.5) ? __fn_midi_admit(off, st, d1, d2);\n"
    } else {
        ""
    };
    let dsp_feed_2 = if feed_dsp_midi {
        "(ok > 0.5) ? __fn_midi_admit(off, st, d1, 0);\n"
    } else {
        ""
    };

    let _ = write!(
        init,
        "function __um_send_short3(off, st, d1, d2) local(ok) (\n\
           ({out_buf})[0] = st;\n\
           ({out_buf} + 1)[0] = d1;\n\
           ({out_buf} + 2)[0] = d2;\n\
           ok = midisend_buf(off, {out_buf}, 3);\n\
           {dsp_feed_3}\
           ok;\n\
         );\n\
         function __um_send_short2(off, st, d1) local(ok) (\n\
           ({out_buf})[0] = st;\n\
           ({out_buf} + 1)[0] = d1;\n\
           ok = midisend_buf(off, {out_buf}, 2);\n\
           {dsp_feed_2}\
           ok;\n\
         );\n\
         function __um_emit_current(off) local(k, ch, nt, v, raw14, st, d1, d2, ok) (\n\
           k = __um_o_kind;\n\
           ((k >= 0) && (0 >= k)) ? (\n\
             ch = __um_clamp(__um_trunc(__um_o_ch), 0, 15);\n\
             nt = __um_clamp(__um_trunc(__um_o_note), 0, 127);\n\
             (__um_trk_can_admit(ch, nt) > 0.5) ? (\n\
               st = 144 | ch; d1 = nt; d2 = __um_enc_on_vel7(__um_o_val);\n\
               ok = __um_send_short3(off, st, d1, d2);\n\
               (ok > 0.5) ? __um_trk_note_on(ch, nt) : __um_trk_mark_all();\n\
             ) : ( __um_trk_mark_all(); );\n\
           ) : ((k >= 1) && (1 >= k)) ? (\n\
             ch = __um_clamp(__um_trunc(__um_o_ch), 0, 15);\n\
             nt = __um_clamp(__um_trunc(__um_o_note), 0, 127);\n\
             st = 128 | ch; d1 = nt; d2 = __um_enc7(__um_o_val);\n\
             ok = __um_send_short3(off, st, d1, d2);\n\
             (ok > 0.5) ? __um_trk_note_off(ch, nt) : __um_trk_mark_all();\n\
           ) : ((k >= 2) && (2 >= k)) ? (\n\
             ch = __um_clamp(__um_trunc(__um_o_ch), 0, 15);\n\
             d1 = __um_clamp(__um_trunc(__um_o_u0), 0, 127);\n\
             d2 = __um_enc7(__um_o_val);\n\
             st = 176 | ch;\n\
             ok = __um_send_short3(off, st, d1, d2);\n\
             (ok > 0.5) ? (\n\
               ((d1 >= 64) && (64 >= d1)) ? __um_trk_sustain(ch, (d2 >= 64) ? 1 : 0);\n\
             ) : ( __um_trk_mark_all(); );\n\
           ) : ((k >= 3) && (3 >= k)) ? (\n\
             ch = __um_clamp(__um_trunc(__um_o_ch), 0, 15);\n\
             raw14 = __um_enc14(__um_o_val);\n\
             st = 224 | ch; d1 = raw14 & 127; d2 = (raw14 >> 7) & 127;\n\
             ok = __um_send_short3(off, st, d1, d2);\n\
             (0.5 > ok) ? __um_trk_mark_all();\n\
           ) : ((k >= 4) && (4 >= k)) ? (\n\
             ch = __um_clamp(__um_trunc(__um_o_ch), 0, 15);\n\
             st = 208 | ch; d1 = __um_enc7(__um_o_val);\n\
             ok = __um_send_short2(off, st, d1);\n\
             (0.5 > ok) ? __um_trk_mark_all();\n\
           ) : ((k >= 5) && (5 >= k)) ? (\n\
             ch = __um_clamp(__um_trunc(__um_o_ch), 0, 15);\n\
             nt = __um_clamp(__um_trunc(__um_o_note), 0, 127);\n\
             st = 160 | ch; d1 = nt; d2 = __um_enc7(__um_o_val);\n\
             ok = __um_send_short3(off, st, d1, d2);\n\
             (0.5 > ok) ? __um_trk_mark_all();\n\
           ) : ((k >= 6) && (6 >= k)) ? (\n\
             ch = __um_clamp(__um_trunc(__um_o_ch), 0, 15);\n\
             ok = 1;\n\
             (__um_o_u1 >= 0) ? (\n\
               ok = __um_send_short3(off, 176 | ch, 0, __um_clamp(__um_trunc(__um_o_u1), 0, 127));\n\
               (0.5 > ok) ? __um_trk_mark_all();\n\
             );\n\
             ((ok > 0.5) && (__um_o_u2 >= 0)) ? (\n\
               ok = __um_send_short3(off, 176 | ch, 32, __um_clamp(__um_trunc(__um_o_u2), 0, 127));\n\
               (0.5 > ok) ? __um_trk_mark_all();\n\
             );\n\
             (ok > 0.5) ? (\n\
               ok = __um_send_short2(off, 192 | ch, __um_clamp(__um_trunc(__um_o_u0), 0, 127));\n\
               (0.5 > ok) ? __um_trk_mark_all();\n\
             );\n\
           ) : ((k >= 11) && (12 >= k)) ? (\n\
             ok = midisend_buf(off, {in_buf}, __um_in_len);\n\
             (0.5 > ok) ? __um_trk_mark_all();\n\
           );\n\
           0;\n\
         );\n"
    );

    // Emit the compiled per-event transform function `__um_process_event(off)`.
    // Each event slot `s` in `0..num_event_locals` has fields:
    // `__um_e{s}_kind`, `_grp`, `_ch`, `_note`, `_nid`, `_val`, `_u0`, `_u1`, `_u2`, `_flg`, `_len`.
    // Return control uses `__um_done` guard so early `return` statements skip subsequent statements.
    init.push_str("function __um_process_event(off) (\n  __um_done = 0;\n");
    emit_jsfx_midi_stmts(program, &midi.body, "  ", &mut init);
    init.push_str("  0;\n);\n");

    // Emit `@block` drain loop using `midirecv_buf`.
    let _ = write!(
        init,
        "function __um_run_block() local(off, len, b0, b1, b2, hi, ch, raw14, last_off) (\n\
           __um_flush_pending(0);\n\
           while ((len = midirecv_buf(off, {in_buf}, {MIDI_SCRATCH_BYTES})) > 0) (\n\
             __um_in_len = len;\n\
             b0 = ({in_buf})[0] & 255;\n\
             b1 = (len > 1) ? (({in_buf} + 1)[0] & 255) : 0;\n\
             b2 = (len > 2) ? (({in_buf} + 2)[0] & 255) : 0;\n\
             hi = b0 & 240;\n\
             ch = b0 & 15;\n\
             __um_e0_grp = 0;\n\
             __um_e0_ch = ch;\n\
             __um_e0_note = -1;\n\
             __um_e0_nid = -1;\n\
             __um_e0_val = 0;\n\
             __um_e0_u0 = -1;\n\
             __um_e0_u1 = -1;\n\
             __um_e0_u2 = -1;\n\
             __um_e0_flg = 0;\n\
             __um_e0_len = len;\n\
             ((b0 >= 240) && (240 >= b0)) ? (\n\
               __um_e0_kind = 11;\n\
               __um_e0_ch = -1;\n\
             ) : ((hi >= 144) && (144 >= hi) && (len >= 3)) ? (\n\
               ((b2 & 127) > 0) ? (\n\
                 __um_e0_kind = 0;\n\
                 __um_e0_note = b1 & 127;\n\
                 __um_e0_val = __um_dec7(b2 & 127);\n\
               ) : (\n\
                 __um_e0_kind = 1;\n\
                 __um_e0_note = b1 & 127;\n\
                 __um_e0_val = 0;\n\
               );\n\
             ) : ((hi >= 128) && (128 >= hi) && (len >= 3)) ? (\n\
               __um_e0_kind = 1;\n\
               __um_e0_note = b1 & 127;\n\
               __um_e0_val = __um_dec7(b2 & 127);\n\
             ) : ((hi >= 176) && (176 >= hi) && (len >= 3)) ? (\n\
               __um_e0_kind = 2;\n\
               __um_e0_u0 = b1 & 127;\n\
               __um_e0_val = __um_dec7(b2 & 127);\n\
             ) : ((hi >= 224) && (224 >= hi) && (len >= 3)) ? (\n\
               __um_e0_kind = 3;\n\
               raw14 = ((b2 & 127) << 7) | (b1 & 127);\n\
               __um_e0_val = __um_dec14(raw14);\n\
             ) : ((hi >= 208) && (208 >= hi) && (len >= 2)) ? (\n\
               __um_e0_kind = 4;\n\
               __um_e0_val = __um_dec7(b1 & 127);\n\
             ) : ((hi >= 160) && (160 >= hi) && (len >= 3)) ? (\n\
               __um_e0_kind = 5;\n\
               __um_e0_note = b1 & 127;\n\
               __um_e0_val = __um_dec7(b2 & 127);\n\
             ) : ((hi >= 192) && (192 >= hi) && (len >= 2)) ? (\n\
               __um_e0_kind = 6;\n\
               __um_e0_u0 = b1 & 127;\n\
             ) : (\n\
               __um_e0_kind = 12;\n\
               __um_e0_ch = -1;\n\
             );\n\
             __um_process_event(off);\n\
           );\n\
           last_off = (samplesblock > 1) ? (floor(samplesblock) - 1) : 0;\n\
           __um_flush_pending(last_off);\n\
           0;\n\
         );\n"
    );

    // Zero tracker memory in `@init`.
    let _ = writeln!(init, "memset({trk_base}, 0, 258);");

    let block = "__um_run_block();\n".to_string();
    (init, block)
}

fn jsfx_num(v: f64) -> String {
    if !v.is_finite() {
        return "0".to_string();
    }
    if v == 0.0 {
        return "0".to_string();
    }
    if v.fract() == 0.0 && v.abs() < 1_000_000_000_000.0 {
        return format!("{:.0}", v);
    }
    let s = format!("{v:.15}");
    let trimmed = s.trim_end_matches('0').trim_end_matches('.');
    if trimmed.is_empty() || trimmed == "-0" {
        "0".to_string()
    } else {
        trimmed.to_string()
    }
}

fn emit_jsfx_midi_expr(program: &Program, expr: &MidiExpr) -> String {
    match expr {
        MidiExpr::Num(v) => jsfx_num(*v),
        MidiExpr::Bool(b) => if *b { "1" } else { "0" }.to_string(),
        MidiExpr::Local(id) => format!("__um_l{id}"),
        MidiExpr::Slider(idx) => {
            let num = program.sliders.get(*idx).map_or(*idx + 1, |s| s.number);
            format!("slider{num}")
        }
        MidiExpr::Host(hf) => match hf {
            MidiHostField::SampleRate => "srate".to_string(),
            MidiHostField::BlockSize => "samplesblock".to_string(),
            MidiHostField::Tempo => "tempo".to_string(),
            MidiHostField::PlayState => "play_state".to_string(),
            MidiHostField::PlayPosition => "play_position".to_string(),
            MidiHostField::BeatPosition => "beat_position".to_string(),
            MidiHostField::TimeSigNum => "ts_num".to_string(),
            MidiHostField::TimeSigDenom => "ts_denom".to_string(),
        },
        MidiExpr::EventField(ev, field) => match field {
            MidiEventField::Group => format!("__um_e{ev}_grp"),
            MidiEventField::Channel => format!("__um_e{ev}_ch"),
            MidiEventField::Note => format!("__um_e{ev}_note"),
            MidiEventField::NoteId => format!("__um_e{ev}_nid"),
            MidiEventField::Velocity
            | MidiEventField::Value
            | MidiEventField::Pressure
            | MidiEventField::Semitones => format!("__um_e{ev}_val"),
            MidiEventField::AttributeType
            | MidiEventField::Controller
            | MidiEventField::Program
            | MidiEventField::Index => format!("__um_e{ev}_u0"),
            MidiEventField::AttributeData | MidiEventField::BankMsb => format!("__um_e{ev}_u1"),
            MidiEventField::BankLsb => format!("__um_e{ev}_u2"),
            MidiEventField::Registered | MidiEventField::Reset => {
                format!("((__um_e{ev}_flg & 1) > 0.5)")
            }
            MidiEventField::Detach => format!("((__um_e{ev}_flg & 2) > 0.5)"),
            MidiEventField::Length => format!("__um_e{ev}_len"),
        },
        MidiExpr::HasEventField(ev, field) => match field {
            MidiEventField::Group => "1".to_string(),
            MidiEventField::Channel => format!("(__um_e{ev}_ch >= 0)"),
            MidiEventField::Note => format!("(__um_e{ev}_note >= 0)"),
            MidiEventField::NoteId => format!("(__um_e{ev}_nid >= 0)"),
            MidiEventField::AttributeType => format!("(__um_e{ev}_u0 >= 0)"),
            MidiEventField::AttributeData => format!("(__um_e{ev}_u1 >= 0)"),
            MidiEventField::BankMsb => format!("(__um_e{ev}_u1 >= 0)"),
            MidiEventField::BankLsb => format!("(__um_e{ev}_u2 >= 0)"),
            _ => "1".to_string(),
        },
        MidiExpr::IsKind(ev, tag) => match tag {
            MidiKindTag::Other => format!("(__um_e{ev}_kind >= 11)"),
            other => {
                let k = *other as u8;
                format!("((__um_e{ev}_kind >= {k}) && ({k} >= __um_e{ev}_kind))")
            }
        },
        MidiExpr::IsFormat(ev, fmt) => {
            let k = *fmt as u8;
            format!("((__um_e{ev}_kind >= {k}) && ({k} >= __um_e{ev}_kind))")
        }
        MidiExpr::Unary(op, inner) => {
            let a = emit_jsfx_midi_expr(program, inner);
            match op {
                MidiUnaryOp::Neg => format!("(-({a}))"),
                MidiUnaryOp::Not => format!("(!({a}))"),
                MidiUnaryOp::BitNot => format!("(({a}) ~ -1)"),
            }
        }
        MidiExpr::Binary(op, lhs, rhs) => {
            let a = emit_jsfx_midi_expr(program, lhs);
            let b = emit_jsfx_midi_expr(program, rhs);
            match op {
                MidiBinaryOp::Add => format!("(({a}) + ({b}))"),
                MidiBinaryOp::Sub => format!("(({a}) - ({b}))"),
                MidiBinaryOp::Mul => format!("(({a}) * ({b}))"),
                MidiBinaryOp::Div => format!("(((({b}) >= 0) && (0 >= ({b}))) ? 0 : (({a}) / ({b})))"),
                MidiBinaryOp::Mod => format!("(({a}) % ({b}))"),
                MidiBinaryOp::Eq => format!("((({a}) >= ({b})) && (({b}) >= ({a})))"),
                MidiBinaryOp::Ne => format!("(!((({a}) >= ({b})) && (({b}) >= ({a}))))"),
                MidiBinaryOp::Lt => format!("(({b}) > ({a}))"),
                MidiBinaryOp::Le => format!("(({b}) >= ({a}))"),
                MidiBinaryOp::Gt => format!("(({a}) > ({b}))"),
                MidiBinaryOp::Ge => format!("(({a}) >= ({b}))"),
                MidiBinaryOp::And => format!("(({a}) && ({b}))"),
                MidiBinaryOp::Or => format!("(({a}) || ({b}))"),
                MidiBinaryOp::BitAnd => format!("(({a}) & ({b}))"),
                MidiBinaryOp::BitOr => format!("(({a}) | ({b}))"),
                MidiBinaryOp::BitXor => format!("(({a}) ~ ({b}))"),
                MidiBinaryOp::Shl => format!("(({a}) << ({b}))"),
                MidiBinaryOp::Shr => format!("(({a}) >> ({b}))"),
            }
        }
        MidiExpr::Ternary(c, t, f) => {
            let cs = emit_jsfx_midi_expr(program, c);
            let ts = emit_jsfx_midi_expr(program, t);
            let fs = emit_jsfx_midi_expr(program, f);
            format!("(({cs}) ? ({ts}) : ({fs}))")
        }
        MidiExpr::CallMath(mfn, args) => {
            let a: Vec<String> = args.iter().map(|e| emit_jsfx_midi_expr(program, e)).collect();
            match mfn {
                MidiMathFn::Abs => format!("abs({})", a[0]),
                MidiMathFn::Floor => format!("floor({})", a[0]),
                MidiMathFn::Ceil => format!("ceil({})", a[0]),
                MidiMathFn::Round => format!("__um_round({})", a[0]),
                MidiMathFn::Trunc => format!("__um_trunc({})", a[0]),
                MidiMathFn::Sign => format!("sign({})", a[0]),
                MidiMathFn::Min => format!("min({}, {})", a[0], a[1]),
                MidiMathFn::Max => format!("max({}, {})", a[0], a[1]),
                MidiMathFn::Pow => format!("pow({}, {})", a[0], a[1]),
                MidiMathFn::Sqrt => format!("sqrt({})", a[0]),
                MidiMathFn::Sin => format!("sin({})", a[0]),
                MidiMathFn::Cos => format!("cos({})", a[0]),
                MidiMathFn::Tan => format!("tan({})", a[0]),
                MidiMathFn::Exp => format!("exp({})", a[0]),
                MidiMathFn::Log => format!("log({})", a[0]),
                MidiMathFn::Log10 => format!("log10({})", a[0]),
            }
        }
    }
}

fn emit_jsfx_assign_event(
    program: &Program,
    dst_prefix: &str,
    ev: &MidiEventValue,
    indent: &str,
    out: &mut String,
) {
    match ev {
        MidiEventValue::Var(src) => {
            for suf in [
                "kind", "grp", "ch", "note", "nid", "val", "u0", "u1", "u2", "flg", "len",
            ] {
                let _ = writeln!(out, "{indent}{dst_prefix}_{suf} = __um_e{src}_{suf};");
            }
        }
        MidiEventValue::Construct { base, kind, fields } => {
            if let Some(src) = base {
                for suf in [
                    "kind", "grp", "ch", "note", "nid", "val", "u0", "u1", "u2", "flg", "len",
                ] {
                    let _ = writeln!(out, "{indent}{dst_prefix}_{suf} = __um_e{src}_{suf};");
                }
            } else {
                let _ = writeln!(out, "{indent}{dst_prefix}_kind = -1;");
                let _ = writeln!(out, "{indent}{dst_prefix}_grp = 0;");
                let _ = writeln!(out, "{indent}{dst_prefix}_ch = -1;");
                let _ = writeln!(out, "{indent}{dst_prefix}_note = -1;");
                let _ = writeln!(out, "{indent}{dst_prefix}_nid = -1;");
                let _ = writeln!(out, "{indent}{dst_prefix}_val = 0;");
                let _ = writeln!(out, "{indent}{dst_prefix}_u0 = -1;");
                let _ = writeln!(out, "{indent}{dst_prefix}_u1 = -1;");
                let _ = writeln!(out, "{indent}{dst_prefix}_u2 = -1;");
                let _ = writeln!(out, "{indent}{dst_prefix}_flg = 0;");
                let _ = writeln!(out, "{indent}{dst_prefix}_len = 0;");
            }
            if let Some(k) = kind {
                let _ = writeln!(out, "{indent}{dst_prefix}_kind = {};", *k as u8);
            }
            for (field, val_opt) in fields {
                match (field, val_opt) {
                    (MidiEventField::Group, Some(e)) => {
                        let _ = writeln!(
                            out,
                            "{indent}{dst_prefix}_grp = {};",
                            emit_jsfx_midi_expr(program, e)
                        );
                    }
                    (MidiEventField::Group, None) => {
                        let _ = writeln!(out, "{indent}{dst_prefix}_grp = 0;");
                    }
                    (MidiEventField::Channel, Some(e)) => {
                        let _ = writeln!(
                            out,
                            "{indent}{dst_prefix}_ch = {};",
                            emit_jsfx_midi_expr(program, e)
                        );
                    }
                    (MidiEventField::Channel, None) => {
                        let _ = writeln!(out, "{indent}{dst_prefix}_ch = -1;");
                    }
                    (MidiEventField::Note, Some(e)) => {
                        let _ = writeln!(
                            out,
                            "{indent}{dst_prefix}_note = {};",
                            emit_jsfx_midi_expr(program, e)
                        );
                    }
                    (MidiEventField::Note, None) => {
                        let _ = writeln!(out, "{indent}{dst_prefix}_note = -1;");
                    }
                    (MidiEventField::NoteId, Some(e)) => {
                        let _ = writeln!(
                            out,
                            "{indent}{dst_prefix}_nid = {};",
                            emit_jsfx_midi_expr(program, e)
                        );
                    }
                    (MidiEventField::NoteId, None) => {
                        let _ = writeln!(out, "{indent}{dst_prefix}_nid = -1;");
                    }
                    (
                        MidiEventField::Velocity
                        | MidiEventField::Value
                        | MidiEventField::Pressure
                        | MidiEventField::Semitones,
                        Some(e),
                    ) => {
                        let _ = writeln!(
                            out,
                            "{indent}{dst_prefix}_val = {};",
                            emit_jsfx_midi_expr(program, e)
                        );
                    }
                    (
                        MidiEventField::AttributeType
                        | MidiEventField::Controller
                        | MidiEventField::Program
                        | MidiEventField::Index,
                        Some(e),
                    ) => {
                        let _ = writeln!(
                            out,
                            "{indent}{dst_prefix}_u0 = {};",
                            emit_jsfx_midi_expr(program, e)
                        );
                    }
                    (MidiEventField::AttributeType, None) => {
                        let _ = writeln!(out, "{indent}{dst_prefix}_u0 = -1;");
                    }
                    (MidiEventField::AttributeData | MidiEventField::BankMsb, Some(e)) => {
                        let _ = writeln!(
                            out,
                            "{indent}{dst_prefix}_u1 = {};",
                            emit_jsfx_midi_expr(program, e)
                        );
                    }
                    (MidiEventField::AttributeData | MidiEventField::BankMsb, None) => {
                        let _ = writeln!(out, "{indent}{dst_prefix}_u1 = -1;");
                    }
                    (MidiEventField::BankLsb, Some(e)) => {
                        let _ = writeln!(
                            out,
                            "{indent}{dst_prefix}_u2 = {};",
                            emit_jsfx_midi_expr(program, e)
                        );
                    }
                    (MidiEventField::BankLsb, None) => {
                        let _ = writeln!(out, "{indent}{dst_prefix}_u2 = -1;");
                    }
                    (MidiEventField::Registered | MidiEventField::Reset, Some(e)) => {
                        let ex = emit_jsfx_midi_expr(program, e);
                        let _ = writeln!(
                            out,
                            "{indent}{dst_prefix}_flg = ({dst_prefix}_flg & (1 ~ -1)) | (({ex}) ? 1 : 0);"
                        );
                    }
                    (MidiEventField::Detach, Some(e)) => {
                        let ex = emit_jsfx_midi_expr(program, e);
                        let _ = writeln!(
                            out,
                            "{indent}{dst_prefix}_flg = ({dst_prefix}_flg & (2 ~ -1)) | (({ex}) ? 2 : 0);"
                        );
                    }
                    (MidiEventField::Length, Some(e)) => {
                        let _ = writeln!(
                            out,
                            "{indent}{dst_prefix}_len = {};",
                            emit_jsfx_midi_expr(program, e)
                        );
                    }
                    _ => {}
                }
            }
        }
    }
}

fn emit_jsfx_midi_stmts(
    program: &Program,
    stmts: &[MidiStmt],
    indent: &str,
    out: &mut String,
) {
    for stmt in stmts {
        let _ = writeln!(out, "{indent}(0.5 > __um_done) ? (");
        let inner = format!("{indent}  ");
        match stmt {
            MidiStmt::AssignLocal(slot, expr) => {
                let _ = writeln!(
                    out,
                    "{inner}__um_l{slot} = {};",
                    emit_jsfx_midi_expr(program, expr)
                );
            }
            MidiStmt::AssignEvent(slot, ev) => {
                let prefix = format!("__um_e{slot}");
                emit_jsfx_assign_event(program, &prefix, ev, &inner, out);
            }
            MidiStmt::If {
                cond,
                then_branch,
                else_branch,
            } => {
                let c = emit_jsfx_midi_expr(program, cond);
                let _ = writeln!(out, "{inner}({c}) ? (");
                emit_jsfx_midi_stmts(program, then_branch, &format!("{inner}  "), out);
                if else_branch.is_empty() {
                    let _ = writeln!(out, "{inner});");
                } else {
                    let _ = writeln!(out, "{inner}) : (");
                    emit_jsfx_midi_stmts(program, else_branch, &format!("{inner}  "), out);
                    let _ = writeln!(out, "{inner});");
                }
            }
            MidiStmt::EmitAndReturn(events) => {
                for ev in events {
                    emit_jsfx_assign_event(program, "__um_o", ev, &inner, out);
                    let _ = writeln!(out, "{inner}__um_emit_current(off);");
                }
                let _ = writeln!(out, "{inner}__um_done = 1;");
            }
        }
        let _ = writeln!(out, "{indent});");
    }
}

// ===========================================================================
// Native Rust Codegen for `useMidi` (Zero Heap Allocations, Full MIDI 1.0/2.0)
// ===========================================================================

/// Self-contained zero-dependency Rust types & codec helpers emitted into `dsp.rs` when `useMidi`
/// is present. Matches `gedk_fx_plugin_runtime::midi::raw_kind` 1-to-1.
pub const RUST_USE_MIDI_PRELUDE_SRC: &str = r#"const GEDK_MIDI_MAX_EVENTS: usize = 1024;
const GEDK_MIDI_MAX_SYSEX: usize = 512;
const GEDK_MIDI_RAW_NONE_U16: u16 = 0xFFFF;

#[derive(Clone, Copy)]
struct GedkMidiEv {
    sample_offset: u32,
    group: u8,
    kind: u8,
    channel: i16,
    note: i16,
    note_id: i32,
    val_f64: f64,
    u0: u16,
    u1: u16,
    u2: u16,
    flags: u8,
    byte_len: u16,
    bytes: [u8; GEDK_MIDI_MAX_SYSEX],
    ump_words: u8,
    ump: [u32; 4],
}

impl Default for GedkMidiEv {
    fn default() -> Self {
        Self {
            sample_offset: 0,
            group: 0,
            kind: 255,
            channel: -1,
            note: -1,
            note_id: -1,
            val_f64: 0.0,
            u0: GEDK_MIDI_RAW_NONE_U16,
            u1: GEDK_MIDI_RAW_NONE_U16,
            u2: GEDK_MIDI_RAW_NONE_U16,
            flags: 0,
            byte_len: 0,
            bytes: [0u8; GEDK_MIDI_MAX_SYSEX],
            ump_words: 0,
            ump: [0u32; 4],
        }
    }
}

#[inline]
fn gedk_um_dec7(v7: u8) -> f64 {
    let v = v7 & 0x7F;
    if v <= 64 {
        (v as f64) / 128.0_f64
    } else {
        0.5_f64 + ((v - 64) as f64) / 126.0_f64
    }
}

#[inline]
fn gedk_um_enc7(x: f64) -> u8 {
    let c = if x.is_finite() { x.clamp(0.0_f64, 1.0_f64) } else { 0.0_f64 };
    if c <= 0.5_f64 {
        (c * 128.0_f64).round().clamp(0.0_f64, 64.0_f64) as u8
    } else {
        (64.0_f64 + ((c - 0.5_f64) * 126.0_f64).round()).clamp(64.0_f64, 127.0_f64) as u8
    }
}

#[inline]
fn gedk_um_enc_on_vel7(x: f64) -> u8 {
    gedk_um_enc7(x).max(1)
}

#[inline]
fn gedk_um_dec14(v14: u16) -> f64 {
    let v = v14.min(16383);
    if v <= 8192 {
        ((v as f64) - 8192.0_f64) / 8192.0_f64
    } else {
        ((v as f64) - 8192.0_f64) / 8191.0_f64
    }
}

#[inline]
fn gedk_um_enc14(x: f64) -> u16 {
    let c = if x.is_finite() { x.clamp(-1.0_f64, 1.0_f64) } else { 0.0_f64 };
    if c <= 0.0_f64 {
        (8192.0_f64 + (c * 8192.0_f64).round()).clamp(0.0_f64, 8192.0_f64) as u16
    } else {
        (8192.0_f64 + (c * 8191.0_f64).round()).clamp(8192.0_f64, 16383.0_f64) as u16
    }
}

#[inline]
fn gedk_um_from_short(offset: u32, status: u8, d1: u8, d2: u8) -> GedkMidiEv {
    let mut ev = GedkMidiEv::default();
    ev.sample_offset = offset;
    let hi = status & 0xF0;
    let ch = (status & 0x0F) as i16;
    match hi {
        0x90 => {
            ev.channel = ch;
            ev.note = (d1 & 0x7F) as i16;
            if (d2 & 0x7F) > 0 {
                ev.kind = 0;
                ev.val_f64 = gedk_um_dec7(d2);
            } else {
                ev.kind = 1;
                ev.val_f64 = 0.0_f64;
            }
        }
        0x80 => {
            ev.kind = 1;
            ev.channel = ch;
            ev.note = (d1 & 0x7F) as i16;
            ev.val_f64 = gedk_um_dec7(d2);
        }
        0xB0 => {
            ev.kind = 2;
            ev.channel = ch;
            ev.u0 = (d1 & 0x7F) as u16;
            ev.val_f64 = gedk_um_dec7(d2);
        }
        0xE0 => {
            ev.kind = 3;
            ev.channel = ch;
            let raw14 = (((d2 & 0x7F) as u16) << 7) | ((d1 & 0x7F) as u16);
            ev.val_f64 = gedk_um_dec14(raw14);
        }
        0xD0 => {
            ev.kind = 4;
            ev.channel = ch;
            ev.val_f64 = gedk_um_dec7(d1);
        }
        0xA0 => {
            ev.kind = 5;
            ev.channel = ch;
            ev.note = (d1 & 0x7F) as i16;
            ev.val_f64 = gedk_um_dec7(d2);
        }
        0xC0 => {
            ev.kind = 6;
            ev.channel = ch;
            ev.u0 = (d1 & 0x7F) as u16;
        }
        _ => {
            ev.kind = 12;
            let len = match status {
                0xF1 | 0xF3 => 2usize,
                0xF2 => 3usize,
                _ => 1usize,
            };
            ev.byte_len = len as u16;
            ev.bytes[0] = status;
            if len > 1 { ev.bytes[1] = d1; }
            if len > 2 { ev.bytes[2] = d2; }
        }
    }
    ev
}

#[inline]
fn gedk_um_truthy(x: f64) -> bool {
    x != 0.0_f64 && !x.is_nan()
}

#[inline]
fn gedk_um_div(a: f64, b: f64) -> f64 {
    if b == 0.0_f64 { 0.0_f64 } else { a / b }
}
"#;

/// Emits the default raw native MIDI bridge methods on `Dsp` structs that do NOT have `useMidi`,
/// delegating cleanly to `push_midi_short` / `push_midi_sysex` / `drain_midi_out`.
pub fn emit_rust_default_native_midi_bridge(out: &mut String) {
    out.push_str(
        "    pub fn set_midi_out_budget(&mut self, _remaining: usize) {}\n\n\
         \x20   #[allow(clippy::too_many_arguments)]\n\
         \x20   pub fn push_native_midi_raw(\n\
         \x20       &mut self,\n\
         \x20       sample_offset: u32,\n\
         \x20       _group: u8,\n\
         \x20       kind: u8,\n\
         \x20       channel: i16,\n\
         \x20       note: i16,\n\
         \x20       _note_id: i32,\n\
         \x20       val_f64: f64,\n\
         \x20       u0: u16,\n\
         \x20       u1: u16,\n\
         \x20       u2: u16,\n\
         \x20       _flags: u8,\n\
         \x20       opaque_bytes: &[u8],\n\
         \x20       _opaque_ump: &[u32; 4],\n\
         \x20       _opaque_words: u8,\n\
         \x20   ) {\n\
         \x20       let ch = (channel.clamp(0, 15)) as u8;\n\
         \x20       let nt = (note.clamp(0, 127)) as u8;\n\
         \x20       let enc7 = |x: f64| -> u8 {\n\
         \x20           let c = if x.is_finite() { x.clamp(0.0, 1.0) } else { 0.0 };\n\
         \x20           if c <= 0.5 { (c * 128.0).round().clamp(0.0, 64.0) as u8 }\n\
         \x20           else { (64.0 + ((c - 0.5) * 126.0).round()).clamp(64.0, 127.0) as u8 }\n\
         \x20       };\n\
         \x20       match kind {\n\
         \x20           0 => self.push_midi_short(sample_offset, 0x90 | ch, nt, enc7(val_f64).max(1)),\n\
         \x20           1 => self.push_midi_short(sample_offset, 0x80 | ch, nt, enc7(val_f64)),\n\
         \x20           2 => self.push_midi_short(sample_offset, 0xB0 | ch, (u0 & 0x7F) as u8, enc7(val_f64)),\n\
         \x20           3 => {\n\
         \x20               let c = if val_f64.is_finite() { val_f64.clamp(-1.0, 1.0) } else { 0.0 };\n\
         \x20               let raw = if c <= 0.0 {\n\
         \x20                   (8192.0 + (c * 8192.0).round()).clamp(0.0, 8192.0) as u16\n\
         \x20               } else {\n\
         \x20                   (8192.0 + (c * 8191.0).round()).clamp(8192.0, 16383.0) as u16\n\
         \x20               };\n\
         \x20               self.push_midi_short(sample_offset, 0xE0 | ch, (raw & 0x7F) as u8, ((raw >> 7) & 0x7F) as u8);\n\
         \x20           }\n\
         \x20           4 => self.push_midi_short(sample_offset, 0xD0 | ch, enc7(val_f64), 0),\n\
         \x20           5 => self.push_midi_short(sample_offset, 0xA0 | ch, nt, enc7(val_f64)),\n\
         \x20           6 => {\n\
         \x20               if u1 != 0xFFFF { self.push_midi_short(sample_offset, 0xB0 | ch, 0, (u1 & 0x7F) as u8); }\n\
         \x20               if u2 != 0xFFFF { self.push_midi_short(sample_offset, 0xB0 | ch, 32, (u2 & 0x7F) as u8); }\n\
         \x20               self.push_midi_short(sample_offset, 0xC0 | ch, (u0 & 0x7F) as u8, 0);\n\
         \x20           }\n\
         \x20           11 => self.push_midi_sysex(sample_offset, opaque_bytes),\n\
         \x20           12 if !opaque_bytes.is_empty() => {\n\
         \x20               self.push_midi_short(\n\
         \x20                   sample_offset,\n\
         \x20                   opaque_bytes[0],\n\
         \x20                   opaque_bytes.get(1).copied().unwrap_or(0),\n\
         \x20                   opaque_bytes.get(2).copied().unwrap_or(0),\n\
         \x20               );\n\
         \x20           }\n\
         \x20           _ => {}\n\
         \x20       }\n\
         \x20   }\n\n\
         \x20   #[allow(clippy::too_many_arguments)]\n\
         \x20   pub fn drain_native_midi_raw<F>(&mut self, mut f: F)\n\
         \x20   where\n\
         \x20       F: FnMut(u32, u8, u8, i16, i16, i32, f64, u16, u16, u16, u8, &[u8], &[u32; 4], u8),\n\
         \x20   {\n\
         \x20       let zero_ump = [0u32; 4];\n\
         \x20       let dec7 = |v7: u8| -> f64 {\n\
         \x20           let v = v7 & 0x7F;\n\
         \x20           if v <= 64 { (v as f64) / 128.0 } else { 0.5 + ((v - 64) as f64) / 126.0 }\n\
         \x20       };\n\
         \x20       self.drain_midi_out(|off, bytes| {\n\
         \x20           if bytes.is_empty() { return; }\n\
         \x20           let b0 = bytes[0];\n\
         \x20           if b0 == 0xF0 {\n\
         \x20               f(off, 0, 11, -1, -1, -1, 0.0, 0, 0xFFFF, 0xFFFF, 0, bytes, &zero_ump, 0);\n\
         \x20               return;\n\
         \x20           }\n\
         \x20           let b1 = bytes.get(1).copied().unwrap_or(0);\n\
         \x20           let b2 = bytes.get(2).copied().unwrap_or(0);\n\
         \x20           let ch = (b0 & 0x0F) as i16;\n\
         \x20           match b0 & 0xF0 {\n\
         \x20               0x90 if bytes.len() >= 3 && (b2 & 0x7F) > 0 => {\n\
         \x20                   f(off, 0, 0, ch, (b1 & 0x7F) as i16, -1, dec7(b2), 0xFFFF, 0xFFFF, 0xFFFF, 0, &[], &zero_ump, 0);\n\
         \x20               }\n\
         \x20               0x90 if bytes.len() >= 3 => {\n\
         \x20                   f(off, 0, 1, ch, (b1 & 0x7F) as i16, -1, 0.0, 0xFFFF, 0xFFFF, 0xFFFF, 0, &[], &zero_ump, 0);\n\
         \x20               }\n\
         \x20               0x80 if bytes.len() >= 3 => {\n\
         \x20                   f(off, 0, 1, ch, (b1 & 0x7F) as i16, -1, dec7(b2), 0xFFFF, 0xFFFF, 0xFFFF, 0, &[], &zero_ump, 0);\n\
         \x20               }\n\
         \x20               0xB0 if bytes.len() >= 3 => {\n\
         \x20                   f(off, 0, 2, ch, -1, -1, dec7(b2), (b1 & 0x7F) as u16, 0xFFFF, 0xFFFF, 0, &[], &zero_ump, 0);\n\
         \x20               }\n\
         \x20               0xE0 if bytes.len() >= 3 => {\n\
         \x20                   let raw = (((b2 & 0x7F) as u16) << 7) | ((b1 & 0x7F) as u16);\n\
         \x20                   let v = if raw <= 8192 { ((raw as f64) - 8192.0) / 8192.0 } else { ((raw as f64) - 8192.0) / 8191.0 };\n\
         \x20                   f(off, 0, 3, ch, -1, -1, v, 0, 0xFFFF, 0xFFFF, 0, &[], &zero_ump, 0);\n\
         \x20               }\n\
         \x20               0xD0 if bytes.len() >= 2 => {\n\
         \x20                   f(off, 0, 4, ch, -1, -1, dec7(b1), 0, 0xFFFF, 0xFFFF, 0, &[], &zero_ump, 0);\n\
         \x20               }\n\
         \x20               0xA0 if bytes.len() >= 3 => {\n\
         \x20                   f(off, 0, 5, ch, (b1 & 0x7F) as i16, -1, dec7(b2), 0, 0xFFFF, 0xFFFF, 0, &[], &zero_ump, 0);\n\
         \x20               }\n\
         \x20               0xC0 if bytes.len() >= 2 => {\n\
         \x20                   f(off, 0, 6, ch, -1, -1, 0.0, (b1 & 0x7F) as u16, 0xFFFF, 0xFFFF, 0, &[], &zero_ump, 0);\n\
         \x20               }\n\
         \x20               _ => {\n\
         \x20                   f(off, 0, 12, -1, -1, -1, 0.0, 0, 0xFFFF, 0xFFFF, 0, bytes, &zero_ump, 0);\n\
         \x20               }\n\
         \x20           }\n\
         \x20       });\n\
         \x20   }\n\n",
    );
}

/// Emits the Rust `useMidi` methods (`push_native_midi_raw`, `drain_native_midi_raw`,
/// `push_midi_short`, `push_midi_sysex`, `drain_midi_out`, `take_midi_dropped`,
/// `run_use_midi_block`, `process_one_use_midi_event`, `emit_use_midi_event`) inside `impl Dsp`.
pub fn emit_rust_use_midi_methods(
    midi: &FunctionalMidiProgram,
    feed_dsp_midi: bool,
    out: &mut String,
) {
    // Public MIDI I/O entry points (zero audio-thread heap allocations).
    out.push_str(
        "    #[allow(clippy::too_many_arguments)]\n\
         \x20   pub fn push_native_midi_raw(\n\
         \x20       &mut self,\n\
         \x20       sample_offset: u32,\n\
         \x20       group: u8,\n\
         \x20       kind: u8,\n\
         \x20       channel: i16,\n\
         \x20       note: i16,\n\
         \x20       note_id: i32,\n\
         \x20       val_f64: f64,\n\
         \x20       u0: u16,\n\
         \x20       u1: u16,\n\
         \x20       u2: u16,\n\
         \x20       flags: u8,\n\
         \x20       opaque_bytes: &[u8],\n\
         \x20       opaque_ump: &[u32; 4],\n\
         \x20       opaque_words: u8,\n\
         \x20   ) {\n\
         \x20       if !self.use_midi_in_fresh {\n\
         \x20           self.use_midi_in.clear();\n\
         \x20           self.use_midi_in_fresh = true;\n\
         \x20       }\n\
         \x20       if self.use_midi_in.len() >= GEDK_MIDI_MAX_EVENTS {\n\
         \x20           self.use_midi_dropped = self.use_midi_dropped.saturating_add(1);\n\
         \x20           return;\n\
         \x20       }\n\
         \x20       if opaque_bytes.len() > GEDK_MIDI_MAX_SYSEX {\n\
         \x20           self.use_midi_dropped = self.use_midi_dropped.saturating_add(1);\n\
         \x20           return;\n\
         \x20       }\n\
         \x20       let mut ev = GedkMidiEv {\n\
         \x20           sample_offset,\n\
         \x20           group: group & 0x0F,\n\
         \x20           kind,\n\
         \x20           channel,\n\
         \x20           note,\n\
         \x20           note_id,\n\
         \x20           val_f64,\n\
         \x20           u0,\n\
         \x20           u1,\n\
         \x20           u2,\n\
         \x20           flags,\n\
         \x20           byte_len: opaque_bytes.len() as u16,\n\
         \x20           bytes: [0u8; GEDK_MIDI_MAX_SYSEX],\n\
         \x20           ump_words: opaque_words.min(4),\n\
         \x20           ump: *opaque_ump,\n\
         \x20       };\n\
         \x20       if !opaque_bytes.is_empty() {\n\
         \x20           ev.bytes[..opaque_bytes.len()].copy_from_slice(opaque_bytes);\n\
         \x20       }\n\
         \x20       self.use_midi_in.push(ev);\n\
         \x20   }\n\n\
         \x20   #[allow(clippy::too_many_arguments)]\n\
         \x20   pub fn drain_native_midi_raw<F>(&mut self, mut f: F)\n\
         \x20   where\n\
         \x20       F: FnMut(u32, u8, u8, i16, i16, i32, f64, u16, u16, u16, u8, &[u8], &[u32; 4], u8),\n\
         \x20   {\n\
         \x20       for ev in &self.use_midi_out {\n\
         \x20           let blen = (ev.byte_len as usize).min(GEDK_MIDI_MAX_SYSEX);\n\
         \x20           f(\n\
         \x20               ev.sample_offset,\n\
         \x20               ev.group,\n\
         \x20               ev.kind,\n\
         \x20               ev.channel,\n\
         \x20               ev.note,\n\
         \x20               ev.note_id,\n\
         \x20               ev.val_f64,\n\
         \x20               ev.u0,\n\
         \x20               ev.u1,\n\
         \x20               ev.u2,\n\
         \x20               ev.flags,\n\
         \x20               &ev.bytes[..blen],\n\
         \x20               &ev.ump,\n\
         \x20               ev.ump_words,\n\
         \x20           );\n\
         \x20       }\n\
         \x20       self.use_midi_out.clear();\n\
         \x20   }\n\n\
         \x20   pub fn push_midi_short(&mut self, offset: u32, status: u8, data1: u8, data2: u8) {\n\
         \x20       if !self.use_midi_in_fresh {\n\
         \x20           self.use_midi_in.clear();\n\
         \x20           self.use_midi_in_fresh = true;\n\
         \x20       }\n\
         \x20       if self.use_midi_in.len() >= GEDK_MIDI_MAX_EVENTS {\n\
         \x20           self.use_midi_dropped = self.use_midi_dropped.saturating_add(1);\n\
         \x20           return;\n\
         \x20       }\n\
         \x20       self.use_midi_in.push(gedk_um_from_short(offset, status, data1, data2));\n\
         \x20   }\n\n\
         \x20   pub fn push_midi_sysex(&mut self, offset: u32, bytes: &[u8]) {\n\
         \x20       if !self.use_midi_in_fresh {\n\
         \x20           self.use_midi_in.clear();\n\
         \x20           self.use_midi_in_fresh = true;\n\
         \x20       }\n\
         \x20       if bytes.is_empty() || bytes.len() > GEDK_MIDI_MAX_SYSEX || self.use_midi_in.len() >= GEDK_MIDI_MAX_EVENTS {\n\
         \x20           self.use_midi_dropped = self.use_midi_dropped.saturating_add(1);\n\
         \x20           return;\n\
         \x20       }\n\
         \x20       let mut ev = GedkMidiEv::default();\n\
         \x20       ev.sample_offset = offset;\n\
         \x20       ev.kind = 11;\n\
         \x20       ev.byte_len = bytes.len() as u16;\n\
         \x20       ev.bytes[..bytes.len()].copy_from_slice(bytes);\n\
         \x20       self.use_midi_in.push(ev);\n\
         \x20   }\n\n",
    );
    if feed_dsp_midi {
        out.push_str(
            "    pub fn advance_midi_to(&mut self, sample_offset: usize) {\n\
             \x20       while (self.fn_midi_sample_pos as usize) < sample_offset {\n\
             \x20           self.advance_midi_sample();\n\
             \x20       }\n\
             \x20   }\n\n\
             \x20   pub fn sync_midi_only(&mut self, samplesblock: usize) {\n\
             \x20       self.sync_fn_midi_only(samplesblock);\n\
             \x20   }\n\n",
        );
    } else {
        out.push_str(
            "    pub fn advance_midi_to(&mut self, _sample_offset: usize) {}\n\n\
             \x20   pub fn sync_midi_only(&mut self, _samplesblock: usize) {}\n\n",
        );
    }
    out.push_str(
        "    pub fn drain_midi_out<F: FnMut(u32, &[u8])>(&mut self, mut f: F) {\n\
         \x20       for ev in &self.use_midi_out {\n\
         \x20           let off = ev.sample_offset;\n\
         \x20           let ch = (ev.channel.clamp(0, 15)) as u8;\n\
         \x20           let nt = (ev.note.clamp(0, 127)) as u8;\n\
         \x20           match ev.kind {\n\
         \x20               0 => f(off, &[0x90 | ch, nt, gedk_um_enc_on_vel7(ev.val_f64)]),\n\
         \x20               1 => f(off, &[0x80 | ch, nt, gedk_um_enc7(ev.val_f64)]),\n\
         \x20               2 => f(off, &[0xB0 | ch, (ev.u0 & 0x7F) as u8, gedk_um_enc7(ev.val_f64)]),\n\
         \x20               3 => {\n\
         \x20                   let raw = gedk_um_enc14(ev.val_f64);\n\
         \x20                   f(off, &[0xE0 | ch, (raw & 0x7F) as u8, ((raw >> 7) & 0x7F) as u8]);\n\
         \x20               }\n\
         \x20               4 => f(off, &[0xD0 | ch, gedk_um_enc7(ev.val_f64)]),\n\
         \x20               5 => f(off, &[0xA0 | ch, nt, gedk_um_enc7(ev.val_f64)]),\n\
         \x20               6 => {\n\
         \x20                   if ev.u1 != GEDK_MIDI_RAW_NONE_U16 { f(off, &[0xB0 | ch, 0, (ev.u1 & 0x7F) as u8]); }\n\
         \x20                   if ev.u2 != GEDK_MIDI_RAW_NONE_U16 { f(off, &[0xB0 | ch, 32, (ev.u2 & 0x7F) as u8]); }\n\
         \x20                   f(off, &[0xC0 | ch, (ev.u0 & 0x7F) as u8]);\n\
         \x20               }\n\
         \x20               11 | 12 => {\n\
         \x20                   let blen = (ev.byte_len as usize).min(GEDK_MIDI_MAX_SYSEX);\n\
         \x20                   if blen > 0 { f(off, &ev.bytes[..blen]); }\n\
         \x20               }\n\
         \x20               _ => {}\n\
         \x20           }\n\
         \x20       }\n\
         \x20       self.use_midi_out.clear();\n\
         \x20   }\n\n",
    );

    if feed_dsp_midi {
        out.push_str(
            "    pub fn take_midi_dropped(&mut self) -> u32 {\n\
             \x20       let d = self.use_midi_dropped;\n\
             \x20       self.use_midi_dropped = 0;\n\
             \x20       d.saturating_add(self.fn_midi_dropped_reset())\n\
             \x20   }\n\n",
        );
    } else {
        out.push_str(
            "    pub fn take_midi_dropped(&mut self) -> u32 {\n\
             \x20       let d = self.use_midi_dropped;\n\
             \x20       self.use_midi_dropped = 0;\n\
             \x20       d\n\
             \x20   }\n\n",
        );
    }

    // `set_midi_out_budget` + `emit_use_midi_event`: shared bounded admission respecting remaining
    // host-callback budget across automation splits, then pushes to `use_midi_out` AND (if chained)
    // feeds `useDsp` at full f64!
    out.push_str(
        "    pub fn set_midi_out_budget(&mut self, remaining: usize) {\n\
         \x20       self.use_midi_out_budget = remaining.min(GEDK_MIDI_MAX_EVENTS);\n\
         \x20   }\n\n",
    );
    out.push_str("    fn emit_use_midi_event(&mut self, ev: GedkMidiEv) {\n");
    out.push_str(
        "        if self.use_midi_out.len() >= self.use_midi_out_budget {\n\
         \x20           self.use_midi_dropped = self.use_midi_dropped.saturating_add(1);\n\
         \x20           return;\n\
         \x20       }\n\
         \x20       self.use_midi_out.push(ev);\n",
    );
    if feed_dsp_midi {
        out.push_str(
            "        let ch = (ev.channel.clamp(0, 15)) as u8;\n\
             \x20       let nt = (ev.note.clamp(0, 127)) as u8;\n\
             \x20       match ev.kind {\n\
             \x20           0 => self.admit_fn_midi_event_f64(ev.sample_offset, 0x90 | ch, nt, gedk_um_enc_on_vel7(ev.val_f64), ev.val_f64.clamp(0.0_f64, 1.0_f64)),\n\
             \x20           1 => self.admit_fn_midi_event_f64(ev.sample_offset, 0x80 | ch, nt, gedk_um_enc7(ev.val_f64), ev.val_f64.clamp(0.0_f64, 1.0_f64)),\n\
             \x20           2 => self.admit_fn_midi_event_f64(ev.sample_offset, 0xB0 | ch, (ev.u0 & 0x7F) as u8, gedk_um_enc7(ev.val_f64), ev.val_f64.clamp(0.0_f64, 1.0_f64)),\n\
             \x20           3 => {\n\
             \x20               let raw = gedk_um_enc14(ev.val_f64);\n\
             \x20               self.admit_fn_midi_event_f64(ev.sample_offset, 0xE0 | ch, (raw & 0x7F) as u8, ((raw >> 7) & 0x7F) as u8, ev.val_f64.clamp(-1.0_f64, 1.0_f64));\n\
             \x20           }\n\
             \x20           4 => self.admit_fn_midi_event_f64(ev.sample_offset, 0xD0 | ch, gedk_um_enc7(ev.val_f64), 0, ev.val_f64.clamp(0.0_f64, 1.0_f64)),\n\
             \x20           _ => {}\n\
             \x20       }\n",
        );
    }
    out.push_str("    }\n\n");

    // `run_use_midi_block`: transforms every queued incoming `GedkMidiEv` in order.
    out.push_str(
        "    fn run_use_midi_block(&mut self) {\n\
         \x20       self.use_midi_out.clear();\n\
         \x20       if !self.use_midi_in_fresh {\n\
         \x20           self.use_midi_in.clear();\n\
         \x20       }\n\
         \x20       self.use_midi_in_fresh = false;\n\
         \x20       let count = self.use_midi_in.len();\n\
         \x20       for i in 0..count {\n\
         \x20           let ev = self.use_midi_in[i];\n\
         \x20           self.process_one_use_midi_event(ev);\n\
         \x20       }\n\
         \x20       self.use_midi_in.clear();\n\
         \x20       self.use_midi_out_budget = GEDK_MIDI_MAX_EVENTS;\n\
         \x20   }\n\n",
    );

    // `process_one_use_midi_event`: compiled `useMidi` transform body.
    out.push_str("    #[allow(unused_variables, unused_mut, unused_assignments, clippy::all)]\n");
    out.push_str("    fn process_one_use_midi_event(&mut self, ev_in: GedkMidiEv) {\n");
    for s in 0..midi.num_scalar_locals {
        let _ = writeln!(out, "        let mut um_l{s}: f64 = 0.0_f64;");
    }
    out.push_str("        let um_e0: GedkMidiEv = ev_in;\n");
    for e in 1..midi.num_event_locals {
        let _ = writeln!(out, "        let mut um_e{e}: GedkMidiEv = GedkMidiEv::default();");
    }
    emit_rust_midi_stmts(&midi.body, "        ", out);
    out.push_str("    }\n\n");
}

fn emit_rust_midi_expr(expr: &MidiExpr) -> String {
    match expr {
        MidiExpr::Num(v) => f64_lit(*v),
        MidiExpr::Bool(b) => if *b { "1.0_f64" } else { "0.0_f64" }.to_string(),
        MidiExpr::Local(id) => format!("um_l{id}"),
        MidiExpr::Slider(idx) => format!("self.sliders[{idx}]"),
        MidiExpr::Host(hf) => match hf {
            MidiHostField::SampleRate => "self.srate".to_string(),
            MidiHostField::BlockSize => "self.samplesblock".to_string(),
            MidiHostField::Tempo => "self.tempo".to_string(),
            MidiHostField::PlayState => "(self.play_state as f64)".to_string(),
            MidiHostField::PlayPosition => "self.play_position".to_string(),
            MidiHostField::BeatPosition => "self.beat_position".to_string(),
            MidiHostField::TimeSigNum => "(self.ts_num as f64)".to_string(),
            MidiHostField::TimeSigDenom => "(self.ts_denom as f64)".to_string(),
        },
        MidiExpr::EventField(ev, field) => match field {
            MidiEventField::Group => format!("(um_e{ev}.group as f64)"),
            MidiEventField::Channel => format!("(um_e{ev}.channel as f64)"),
            MidiEventField::Note => format!("(um_e{ev}.note as f64)"),
            MidiEventField::NoteId => format!("(um_e{ev}.note_id as f64)"),
            MidiEventField::Velocity
            | MidiEventField::Value
            | MidiEventField::Pressure
            | MidiEventField::Semitones => format!("um_e{ev}.val_f64"),
            MidiEventField::AttributeType
            | MidiEventField::Controller
            | MidiEventField::Program
            | MidiEventField::Index => {
                format!("(if um_e{ev}.u0 == GEDK_MIDI_RAW_NONE_U16 {{ -1.0_f64 }} else {{ um_e{ev}.u0 as f64 }})")
            }
            MidiEventField::AttributeData | MidiEventField::BankMsb => {
                format!("(if um_e{ev}.u1 == GEDK_MIDI_RAW_NONE_U16 {{ -1.0_f64 }} else {{ um_e{ev}.u1 as f64 }})")
            }
            MidiEventField::BankLsb => {
                format!("(if um_e{ev}.u2 == GEDK_MIDI_RAW_NONE_U16 {{ -1.0_f64 }} else {{ um_e{ev}.u2 as f64 }})")
            }
            MidiEventField::Registered | MidiEventField::Reset => {
                format!("(if (um_e{ev}.flags & 1) != 0 {{ 1.0_f64 }} else {{ 0.0_f64 }})")
            }
            MidiEventField::Detach => {
                format!("(if (um_e{ev}.flags & 2) != 0 {{ 1.0_f64 }} else {{ 0.0_f64 }})")
            }
            MidiEventField::Length => format!(
                "(if um_e{ev}.kind == 13 {{ (um_e{ev}.ump_words as f64) * 4.0_f64 }} else {{ um_e{ev}.byte_len as f64 }})"
            ),
        },
        MidiExpr::HasEventField(ev, field) => match field {
            MidiEventField::Group => "1.0_f64".to_string(),
            MidiEventField::Channel => format!("(if um_e{ev}.channel >= 0 {{ 1.0_f64 }} else {{ 0.0_f64 }})"),
            MidiEventField::Note => format!("(if um_e{ev}.note >= 0 {{ 1.0_f64 }} else {{ 0.0_f64 }})"),
            MidiEventField::NoteId => format!("(if um_e{ev}.note_id >= 0 {{ 1.0_f64 }} else {{ 0.0_f64 }})"),
            MidiEventField::AttributeType => format!("(if um_e{ev}.u0 != GEDK_MIDI_RAW_NONE_U16 {{ 1.0_f64 }} else {{ 0.0_f64 }})"),
            MidiEventField::AttributeData => format!("(if um_e{ev}.u1 != GEDK_MIDI_RAW_NONE_U16 && (um_e{ev}.flags & 1) != 0 {{ 1.0_f64 }} else {{ 0.0_f64 }})"),
            MidiEventField::BankMsb => format!("(if um_e{ev}.u1 != GEDK_MIDI_RAW_NONE_U16 {{ 1.0_f64 }} else {{ 0.0_f64 }})"),
            MidiEventField::BankLsb => format!("(if um_e{ev}.u2 != GEDK_MIDI_RAW_NONE_U16 {{ 1.0_f64 }} else {{ 0.0_f64 }})"),
            _ => "1.0_f64".to_string(),
        },
        MidiExpr::IsKind(ev, tag) => match tag {
            MidiKindTag::Other => format!("(if um_e{ev}.kind >= 11 {{ 1.0_f64 }} else {{ 0.0_f64 }})"),
            other => {
                let k = *other as u8;
                format!("(if um_e{ev}.kind == {k} {{ 1.0_f64 }} else {{ 0.0_f64 }})")
            }
        },
        MidiExpr::IsFormat(ev, fmt) => {
            let k = *fmt as u8;
            format!("(if um_e{ev}.kind == {k} {{ 1.0_f64 }} else {{ 0.0_f64 }})")
        }
        MidiExpr::Unary(op, inner) => {
            let a = emit_rust_midi_expr(inner);
            match op {
                MidiUnaryOp::Neg => format!("(-({a}))"),
                MidiUnaryOp::Not => format!("(if gedk_um_truthy({a}) {{ 0.0_f64 }} else {{ 1.0_f64 }})"),
                MidiUnaryOp::BitNot => format!("((!(({a}) as i64 as i32)) as f64)"),
            }
        }
        MidiExpr::Binary(op, lhs, rhs) => {
            let a = emit_rust_midi_expr(lhs);
            let b = emit_rust_midi_expr(rhs);
            match op {
                MidiBinaryOp::Add => format!("(({a}) + ({b}))"),
                MidiBinaryOp::Sub => format!("(({a}) - ({b}))"),
                MidiBinaryOp::Mul => format!("(({a}) * ({b}))"),
                MidiBinaryOp::Div => format!("gedk_um_div({a}, {b})"),
                MidiBinaryOp::Mod => format!("(({a}) % ({b}))"),
                MidiBinaryOp::Eq => format!("(if ({a}) == ({b}) {{ 1.0_f64 }} else {{ 0.0_f64 }})"),
                MidiBinaryOp::Ne => format!("(if ({a}) != ({b}) {{ 1.0_f64 }} else {{ 0.0_f64 }})"),
                MidiBinaryOp::Lt => format!("(if ({a}) < ({b}) {{ 1.0_f64 }} else {{ 0.0_f64 }})"),
                MidiBinaryOp::Le => format!("(if ({a}) <= ({b}) {{ 1.0_f64 }} else {{ 0.0_f64 }})"),
                MidiBinaryOp::Gt => format!("(if ({a}) > ({b}) {{ 1.0_f64 }} else {{ 0.0_f64 }})"),
                MidiBinaryOp::Ge => format!("(if ({a}) >= ({b}) {{ 1.0_f64 }} else {{ 0.0_f64 }})"),
                MidiBinaryOp::And => {
                    format!("(if gedk_um_truthy({a}) && gedk_um_truthy({b}) {{ 1.0_f64 }} else {{ 0.0_f64 }})")
                }
                MidiBinaryOp::Or => {
                    format!("(if gedk_um_truthy({a}) || gedk_um_truthy({b}) {{ 1.0_f64 }} else {{ 0.0_f64 }})")
                }
                MidiBinaryOp::BitAnd => format!("(((({a}) as i64 as i32) & (({b}) as i64 as i32)) as f64)"),
                MidiBinaryOp::BitOr => format!("(((({a}) as i64 as i32) | (({b}) as i64 as i32)) as f64)"),
                MidiBinaryOp::BitXor => format!("(((({a}) as i64 as i32) ^ (({b}) as i64 as i32)) as f64)"),
                MidiBinaryOp::Shl => format!("(((({a}) as i64 as i32) << ((({b}) as i64 as u32) & 31)) as f64)"),
                MidiBinaryOp::Shr => format!("(((({a}) as i64 as i32) >> ((({b}) as i64 as u32) & 31)) as f64)"),
            }
        }
        MidiExpr::Ternary(c, t, f) => {
            let cs = emit_rust_midi_expr(c);
            let ts = emit_rust_midi_expr(t);
            let fs = emit_rust_midi_expr(f);
            format!("(if gedk_um_truthy({cs}) {{ {ts} }} else {{ {fs} }})")
        }
        MidiExpr::CallMath(mfn, args) => {
            let a: Vec<String> = args
                .iter()
                .map(|e| emit_rust_midi_expr(e))
                .collect();
            match mfn {
                MidiMathFn::Abs => format!("f64::abs({})", a[0]),
                MidiMathFn::Floor => format!("f64::floor({})", a[0]),
                MidiMathFn::Ceil => format!("f64::ceil({})", a[0]),
                MidiMathFn::Round => format!("f64::round({})", a[0]),
                MidiMathFn::Trunc => format!("f64::trunc({})", a[0]),
                MidiMathFn::Sign => format!("{{ let __s = {}; if __s > 0.0_f64 {{ 1.0_f64 }} else if __s < 0.0_f64 {{ -1.0_f64 }} else {{ 0.0_f64 }} }}", a[0]),
                MidiMathFn::Min => format!("f64::min({}, {})", a[0], a[1]),
                MidiMathFn::Max => format!("f64::max({}, {})", a[0], a[1]),
                MidiMathFn::Pow => format!("f64::powf({}, {})", a[0], a[1]),
                MidiMathFn::Sqrt => format!("f64::sqrt({})", a[0]),
                MidiMathFn::Sin => format!("f64::sin({})", a[0]),
                MidiMathFn::Cos => format!("f64::cos({})", a[0]),
                MidiMathFn::Tan => format!("f64::tan({})", a[0]),
                MidiMathFn::Exp => format!("f64::exp({})", a[0]),
                MidiMathFn::Log => format!("f64::ln({})", a[0]),
                MidiMathFn::Log10 => format!("f64::log10({})", a[0]),
            }
        }
    }
}

fn emit_rust_build_event(
    var_name: &str,
    ev: &MidiEventValue,
    indent: &str,
    out: &mut String,
) {
    match ev {
        MidiEventValue::Var(src) => {
            let _ = writeln!(out, "{indent}let mut {var_name} = um_e{src};");
        }
        MidiEventValue::Construct { base, kind, fields } => {
            if let Some(src) = base {
                let _ = writeln!(out, "{indent}let mut {var_name} = um_e{src};");
            } else {
                let _ = writeln!(out, "{indent}let mut {var_name} = GedkMidiEv::default();");
                let _ = writeln!(out, "{indent}{var_name}.sample_offset = um_e0.sample_offset;");
            }
            if let Some(k) = kind {
                let _ = writeln!(out, "{indent}{var_name}.kind = {};", *k as u8);
            }
            for (field, val_opt) in fields {
                match (field, val_opt) {
                    (MidiEventField::Group, Some(e)) => {
                        let ex = emit_rust_midi_expr(e);
                        let _ = writeln!(
                            out,
                            "{indent}{var_name}.group = ({ex}).trunc().clamp(0.0_f64, 15.0_f64) as u8;"
                        );
                    }
                    (MidiEventField::Group, None) => {
                        let _ = writeln!(out, "{indent}{var_name}.group = 0;");
                    }
                    (MidiEventField::Channel, Some(e)) => {
                        let ex = emit_rust_midi_expr(e);
                        let _ = writeln!(
                            out,
                            "{indent}{var_name}.channel = ({ex}).trunc().clamp(0.0_f64, 15.0_f64) as i16;"
                        );
                    }
                    (MidiEventField::Channel, None) => {
                        let _ = writeln!(out, "{indent}{var_name}.channel = -1;");
                    }
                    (MidiEventField::Note, Some(e)) => {
                        let ex = emit_rust_midi_expr(e);
                        let _ = writeln!(
                            out,
                            "{indent}{var_name}.note = ({ex}).trunc().clamp(0.0_f64, 127.0_f64) as i16;"
                        );
                    }
                    (MidiEventField::Note, None) => {
                        let _ = writeln!(out, "{indent}{var_name}.note = -1;");
                    }
                    (MidiEventField::NoteId, Some(e)) => {
                        let ex = emit_rust_midi_expr(e);
                        let _ = writeln!(
                            out,
                            "{indent}{var_name}.note_id = ({ex}).trunc().clamp(0.0_f64, 2147483647.0_f64) as i32;"
                        );
                    }
                    (MidiEventField::NoteId, None) => {
                        let _ = writeln!(out, "{indent}{var_name}.note_id = -1;");
                    }
                    (
                        MidiEventField::Velocity
                        | MidiEventField::Value
                        | MidiEventField::Pressure
                        | MidiEventField::Semitones,
                        Some(e),
                    ) => {
                        let ex = emit_rust_midi_expr(e);
                        let _ = writeln!(out, "{indent}{var_name}.val_f64 = {ex};");
                    }
                    (MidiEventField::AttributeType, Some(e)) => {
                        let ex = emit_rust_midi_expr(e);
                        let _ = writeln!(
                            out,
                            "{indent}{var_name}.u0 = ({ex}).trunc().clamp(0.0_f64, 255.0_f64) as u16;"
                        );
                    }
                    (MidiEventField::AttributeType, None) => {
                        let _ = writeln!(out, "{indent}{var_name}.u0 = GEDK_MIDI_RAW_NONE_U16;");
                    }
                    (MidiEventField::Controller | MidiEventField::Program, Some(e)) => {
                        let ex = emit_rust_midi_expr(e);
                        let _ = writeln!(
                            out,
                            "{indent}{var_name}.u0 = ({ex}).trunc().clamp(0.0_f64, 127.0_f64) as u16;"
                        );
                    }
                    (MidiEventField::Index, Some(e)) => {
                        let ex = emit_rust_midi_expr(e);
                        let _ = writeln!(
                            out,
                            "{indent}{var_name}.u0 = ({ex}).trunc().clamp(0.0_f64, 255.0_f64) as u16;"
                        );
                    }
                    (MidiEventField::AttributeData, Some(e)) => {
                        let ex = emit_rust_midi_expr(e);
                        let _ = writeln!(
                            out,
                            "{indent}{var_name}.u1 = ({ex}).trunc().clamp(0.0_f64, 65535.0_f64) as u16;\n\
                             {indent}{var_name}.flags |= 1;"
                        );
                    }
                    (MidiEventField::AttributeData, None) => {
                        let _ = writeln!(
                            out,
                            "{indent}{var_name}.u1 = GEDK_MIDI_RAW_NONE_U16;\n\
                             {indent}{var_name}.flags &= !1;"
                        );
                    }
                    (MidiEventField::BankMsb, Some(e)) => {
                        let ex = emit_rust_midi_expr(e);
                        let _ = writeln!(
                            out,
                            "{indent}{var_name}.u1 = ({ex}).trunc().clamp(0.0_f64, 127.0_f64) as u16;"
                        );
                    }
                    (MidiEventField::BankMsb, None) => {
                        let _ = writeln!(out, "{indent}{var_name}.u1 = GEDK_MIDI_RAW_NONE_U16;");
                    }
                    (MidiEventField::BankLsb, Some(e)) => {
                        let ex = emit_rust_midi_expr(e);
                        let _ = writeln!(
                            out,
                            "{indent}{var_name}.u2 = ({ex}).trunc().clamp(0.0_f64, 127.0_f64) as u16;"
                        );
                    }
                    (MidiEventField::BankLsb, None) => {
                        let _ = writeln!(out, "{indent}{var_name}.u2 = GEDK_MIDI_RAW_NONE_U16;");
                    }
                    (MidiEventField::Registered | MidiEventField::Reset, Some(e)) => {
                        let ex = emit_rust_midi_expr(e);
                        let _ = writeln!(
                            out,
                            "{indent}if gedk_um_truthy({ex}) {{ {var_name}.flags |= 1; }} else {{ {var_name}.flags &= !1; }}"
                        );
                    }
                    (MidiEventField::Detach, Some(e)) => {
                        let ex = emit_rust_midi_expr(e);
                        let _ = writeln!(
                            out,
                            "{indent}if gedk_um_truthy({ex}) {{ {var_name}.flags |= 2; }} else {{ {var_name}.flags &= !2; }}"
                        );
                    }
                    _ => {}
                }
            }
        }
    }
}

fn emit_rust_midi_stmts(
    stmts: &[MidiStmt],
    indent: &str,
    out: &mut String,
) {
    for stmt in stmts {
        match stmt {
            MidiStmt::AssignLocal(slot, expr) => {
                let _ = writeln!(
                    out,
                    "{indent}um_l{slot} = {};",
                    emit_rust_midi_expr(expr)
                );
            }
            MidiStmt::AssignEvent(slot, ev) => {
                let _ = writeln!(out, "{indent}{{");
                let inner = format!("{indent}    ");
                emit_rust_build_event("__ev_tmp", ev, &inner, out);
                let _ = writeln!(out, "{inner}um_e{slot} = __ev_tmp;");
                let _ = writeln!(out, "{indent}}}");
            }
            MidiStmt::If {
                cond,
                then_branch,
                else_branch,
            } => {
                let c = emit_rust_midi_expr(cond);
                let _ = writeln!(out, "{indent}if gedk_um_truthy({c}) {{");
                emit_rust_midi_stmts(then_branch, &format!("{indent}    "), out);
                if else_branch.is_empty() {
                    let _ = writeln!(out, "{indent}}}");
                } else {
                    let _ = writeln!(out, "{indent}}} else {{");
                    emit_rust_midi_stmts(
                        else_branch,
                        &format!("{indent}    "),
                        out,
                    );
                    let _ = writeln!(out, "{indent}}}");
                }
            }
            MidiStmt::EmitAndReturn(events) => {
                for (idx, ev) in events.iter().enumerate() {
                    let vname = format!("__out_ev_{idx}");
                    emit_rust_build_event(&vname, ev, indent, out);
                    let _ = writeln!(out, "{indent}self.emit_use_midi_event({vname});");
                }
                let _ = writeln!(out, "{indent}return;");
            }
        }
    }
}

/// Emits a complete standalone `pub struct Dsp` for a pure `useMidi`-only plug-in (no `useDsp`).
#[allow(clippy::too_many_arguments)]
pub fn emit_rust_midi_only_dsp(
    entry: &str,
    midi: &FunctionalMidiProgram,
    params: &[NativeParamMeta],
    panel: &DspProbes,
    num_inputs: usize,
    num_outputs: usize,
    compiled_dsp_trait: Option<&str>,
) -> String {
    let mut out = String::new();
    let _ = writeln!(
        out,
        "{RUST_DSP_HEADER_MARKER} {VERSION} (functional-midi-only) from {entry}. Edit the TypeScript source, not this file.\n"
    );
    out.push_str("#![allow(dead_code, unused_variables, unused_mut, unused_assignments, clippy::all)]\n\n");
    out.push_str(RUST_USE_MIDI_PRELUDE_SRC);
    out.push('\n');

    let num_params = params.len();
    let num_meters = panel.meters.len();
    let num_displays = panel.displays.len();

    let _ = writeln!(out, "pub struct Dsp {{");
    let _ = writeln!(out, "    srate: f64,");
    let _ = writeln!(out, "    samplesblock: f64,");
    let _ = writeln!(out, "    host_block_size: f64,");
    let _ = writeln!(out, "    tempo: f64,");
    let _ = writeln!(out, "    play_state: i32,");
    let _ = writeln!(out, "    play_position: f64,");
    let _ = writeln!(out, "    beat_position: f64,");
    let _ = writeln!(out, "    ts_num: i32,");
    let _ = writeln!(out, "    ts_denom: i32,");
    let _ = writeln!(out, "    sliders: [f64; {num_params}],");
    let _ = writeln!(out, "    meters: [f64; {num_meters}],");
    let _ = writeln!(out, "    displays: Vec<Vec<f64>>,");
    let _ = writeln!(out, "    use_midi_in: Vec<GedkMidiEv>,");
    let _ = writeln!(out, "    use_midi_in_fresh: bool,");
    let _ = writeln!(out, "    use_midi_out: Vec<GedkMidiEv>,");
    let _ = writeln!(out, "    use_midi_out_budget: usize,");
    let _ = writeln!(out, "    use_midi_dropped: u32,");
    let _ = writeln!(out, "}}\n");

    let _ = writeln!(out, "impl Default for Dsp {{ fn default() -> Self {{ Self::new() }} }}\n");
    let _ = writeln!(out, "impl Dsp {{");
    let _ = writeln!(out, "    pub const NUM_INPUTS: usize = {num_inputs};");
    let _ = writeln!(out, "    pub const NUM_OUTPUTS: usize = {num_outputs};");
    let _ = writeln!(out, "    pub const NUM_PARAMS: usize = {num_params};");
    let _ = writeln!(out, "    pub const NUM_METERS: usize = {num_meters};");
    let _ = writeln!(out, "    pub const NUM_DISPLAY_BUFFERS: usize = {num_displays};");
    let _ = writeln!(out, "    pub const IS_INSTRUMENT: bool = false;\n");

    out.push_str("    pub fn new() -> Self {\n");
    out.push_str("        Self {\n");
    out.push_str("            srate: 48000.0_f64,\n");
    out.push_str("            samplesblock: 0.0_f64,\n");
    out.push_str("            host_block_size: 0.0_f64,\n");
    out.push_str("            tempo: 120.0_f64,\n");
    out.push_str("            play_state: 0,\n");
    out.push_str("            play_position: 0.0_f64,\n");
    out.push_str("            beat_position: 0.0_f64,\n");
    out.push_str("            ts_num: 4,\n");
    out.push_str("            ts_denom: 4,\n");
    out.push_str("            sliders: [");
    for (i, p) in params.iter().enumerate() {
        if i > 0 {
            out.push_str(", ");
        }
        out.push_str(&f64_lit(p.default));
    }
    out.push_str("],\n");
    let _ = writeln!(out, "            meters: [0.0_f64; {num_meters}],");
    out.push_str("            displays: vec![");
    for (i, d) in panel.displays.iter().enumerate() {
        if i > 0 {
            out.push_str(", ");
        }
        let _ = write!(out, "vec![0.0_f64; {}]", d.length);
    }
    out.push_str("],\n");
    out.push_str("            use_midi_in: Vec::with_capacity(GEDK_MIDI_MAX_EVENTS),\n");
    out.push_str("            use_midi_in_fresh: false,\n");
    out.push_str("            use_midi_out: Vec::with_capacity(GEDK_MIDI_MAX_EVENTS),\n");
    out.push_str("            use_midi_out_budget: GEDK_MIDI_MAX_EVENTS,\n");
    out.push_str("            use_midi_dropped: 0,\n");
    out.push_str("        }\n    }\n\n");

    out.push_str(
        "    pub fn set_voice_seed(&mut self, _voice_index: u32) {}\n\n\
         \x20   pub fn init(&mut self, sample_rate: f64) {\n\
         \x20       self.srate = if sample_rate > 0.0_f64 { sample_rate } else { 48000.0_f64 };\n\
         \x20       self.reset();\n\
         \x20   }\n\n\
         \x20   pub fn reset(&mut self) {\n\
         \x20       self.use_midi_in.clear();\n\
         \x20       self.use_midi_in_fresh = false;\n\
         \x20       self.use_midi_out.clear();\n\
         \x20       self.use_midi_out_budget = GEDK_MIDI_MAX_EVENTS;\n\
         \x20       self.use_midi_dropped = 0;\n\
         \x20   }\n\n\
         \x20   pub fn set_param(&mut self, index: usize, value: f64) {\n\
         \x20       if index < Self::NUM_PARAMS { self.sliders[index] = value; }\n\
         \x20   }\n\n\
         \x20   pub fn get_param(&self, index: usize) -> f64 {\n\
         \x20       if index < Self::NUM_PARAMS { self.sliders[index] } else { 0.0_f64 }\n\
         \x20   }\n\n\
         \x20   pub fn apply_sliders(&mut self) {}\n\n\
         \x20   pub fn set_transport(\n\
         \x20       &mut self,\n\
         \x20       tempo: f64,\n\
         \x20       play_state: i32,\n\
         \x20       play_position: f64,\n\
         \x20       beat_position: f64,\n\
         \x20       ts_num: i32,\n\
         \x20       ts_denom: i32,\n\
         \x20   ) {\n\
         \x20       self.tempo = tempo;\n\
         \x20       self.play_state = play_state;\n\
         \x20       self.play_position = play_position;\n\
         \x20       self.beat_position = beat_position;\n\
         \x20       self.ts_num = ts_num;\n\
         \x20       self.ts_denom = ts_denom;\n\
         \x20   }\n\n\
         \x20   pub fn set_host_block_size(&mut self, host_frames: usize) {\n\
         \x20       self.host_block_size = host_frames as f64;\n\
         \x20   }\n\n\
         \x20   pub fn begin_block(&mut self, samplesblock: usize) {\n\
         \x20       self.samplesblock = if self.host_block_size > 0.0_f64 { self.host_block_size } else { samplesblock as f64 };\n\
         \x20       self.run_use_midi_block();\n\
         \x20   }\n\n\
         \x20   pub fn process_sample(&mut self, _inputs: &[f64], outputs: &mut [f64]) {\n\
         \x20       for o in outputs.iter_mut() { *o = 0.0_f64; }\n\
         \x20   }\n\n\
         \x20   pub fn process_block(&mut self, _inputs: &[&[f64]], outputs: &mut [&mut [f64]], num_frames: usize) {\n\
         \x20       self.begin_block(num_frames);\n\
         \x20       for ch in outputs.iter_mut() { let n = num_frames.min(ch.len()); ch[..n].fill(0.0_f64); }\n\
         \x20   }\n\n\
         \x20   pub fn process_block_without_begin(&mut self, _inputs: &[&[f64]], outputs: &mut [&mut [f64]], num_frames: usize) {\n\
         \x20       for ch in outputs.iter_mut() { let n = num_frames.min(ch.len()); ch[..n].fill(0.0_f64); }\n\
         \x20   }\n\n\
         \x20   pub fn load_resource_bytes(&mut self, _handle_or_name: &str, _data: &[u8]) {}\n\
         \x20   pub fn load_audio_resource(&mut self, _handle_or_name: &str, _channels: usize, _sample_rate: f64, _interleaved: &[f64]) {}\n\
         \x20   pub fn read_meter(&self, index: usize) -> f64 { self.meters.get(index).copied().unwrap_or(0.0_f64) }\n\
         \x20   pub fn write_meter(&mut self, index: usize, value: f64) { if let Some(m) = self.meters.get_mut(index) { *m = value; } }\n\
         \x20   pub fn display_buffer(&self, index: usize) -> &[f64] { self.displays.get(index).map(|v| v.as_slice()).unwrap_or(&[]) }\n\
         \x20   pub fn pdc_delay(&self) -> f64 { 0.0_f64 }\n\
         \x20   pub fn ext_tail_size(&self) -> f64 { 0.0_f64 }\n\
         \x20   pub fn gain_reduction_db(&self) -> f64 { 0.0_f64 }\n\
         \x20   pub fn serialize_save(&mut self) -> Vec<f64> { Vec::new() }\n\
         \x20   pub fn serialize_load(&mut self, _state: &[f64]) {}\n\n",
    );

    emit_rust_use_midi_methods(midi, false, &mut out);
    out.push_str("}\n");
    crate::native_dsp::emit_compiled_dsp_trait_impl(compiled_dsp_trait, &mut out);
    out
}
