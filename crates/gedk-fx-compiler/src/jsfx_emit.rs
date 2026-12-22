//! REAPER JSFX emitter for functional DSP and MIDI programs.

use std::collections::HashMap;
use std::fmt::Write as _;

use crate::audio_asset::{DecodedAudioAsset, encode_wav_f32, staged_relative_path};
use crate::builtins::MAX_MEMORY_LIMIT;
use crate::functional::SigNode;
use crate::ir::{Curve, Program, Slider};
use crate::{Diagnostic, HEADER_MARKER, Severity, SourceMapEntry, StagedAsset, VERSION};

const MAX_JSFX_SLIDERS: usize = 256;
const DEFAULT_JSFX_MEM_SLOTS: u64 = 8_388_608;

/// Validates JSFX-specific backend limits before emitting `.jsfx` output.
pub(crate) fn validate_jsfx_limits(program: &Program, diags: &mut Vec<Diagnostic>) {
    if program.sliders.len() > MAX_JSFX_SLIDERS {
        let s = &program.sliders[MAX_JSFX_SLIDERS];
        let file = program
            .module_ids
            .get(s.loc.module)
            .cloned()
            .unwrap_or_default();
        diags.push(Diagnostic {
            file,
            line: s.loc.line,
            column: s.loc.column,
            end_line: s.loc.line,
            end_column: s.loc.column,
            start_offset: 0,
            end_offset: 0,
            severity: Severity::Error,
            code: Some("jsfx-slider-limit-exceeded".to_string()),
            message: format!(
                "REAPER JSFX supports at most {MAX_JSFX_SLIDERS} sliders, but this effect declares {}",
                program.sliders.len()
            ),
            related: Vec::new(),
        });
    }

    let base_buf = program
        .buffers
        .iter()
        .map(|b| b.offset.saturating_add(b.length))
        .max()
        .unwrap_or(0);
    let midi_end = program
        .functional_midi
        .as_ref()
        .map(|m| {
            m.jsfx_mem_base
                .saturating_add(crate::functional::midi_codegen::JSFX_USE_MIDI_MEM_SLOTS)
        })
        .unwrap_or(0);
    let fn_slots = program
        .functional
        .as_ref()
        .and_then(|fp| fp.compiled_default.as_ref())
        .map(|c| c.jsfx_mem_slots)
        .unwrap_or(0);
    let total = base_buf.max(midi_end).saturating_add(fn_slots);
    let limit = program.options.maxmem.unwrap_or(MAX_MEMORY_LIMIT);
    if total > limit {
        let file = program.module_ids.last().cloned().unwrap_or_default();
        diags.push(Diagnostic {
            file,
            line: 1,
            column: 1,
            end_line: 1,
            end_column: 1,
            start_offset: 0,
            end_offset: 0,
            severity: Severity::Error,
            code: None,
            message: format!(
                "functional DSP buffers and tables need {total} slots, but JSFX memory holds {limit}"
            ),
            related: Vec::new(),
        });
    }
}

/// Generates a complete REAPER JSFX source file and any staged audio assets.
pub(crate) fn generate(
    program: &Program,
    entry: &str,
) -> (String, Vec<SourceMapEntry>, Vec<StagedAsset>) {
    let mut out = String::with_capacity(8192);
    let _ = writeln!(
        out,
        "{HEADER_MARKER} {VERSION} from {entry}. Edit the TypeScript source, not this file."
    );

    // Description header.
    let desc = program
        .meta
        .description
        .as_deref()
        .or(program.meta.name.as_deref())
        .unwrap_or("gedk Effect");
    let _ = writeln!(out, "desc:{desc}");
    for extra in &program.meta.more_descriptions {
        let _ = writeln!(out, "desc:{extra}");
    }
    if !program.meta.tags.is_empty() {
        let _ = writeln!(out, "tags:{}", program.meta.tags.join(" "));
    }

    // Audio I/O pin declarations.
    let (in_pins, out_pins) = resolve_pins(program);
    if in_pins.is_empty() {
        out.push_str("in_pin:none\n");
    } else {
        for pin in &in_pins {
            let _ = writeln!(out, "in_pin:{pin}");
        }
    }
    if out_pins.is_empty() {
        out.push_str("out_pin:none\n");
    } else {
        for pin in &out_pins {
            let _ = writeln!(out, "out_pin:{pin}");
        }
    }

    // Collect referenced audio assets and stage normalized f32 WAV siblings.
    let mut staged_assets = Vec::new();
    let mut asset_filename_slots: HashMap<usize, usize> = HashMap::new();
    if let Some(fp) = &program.functional {
        let compiled = fp.compiled_default.as_ref();
        let graph = compiled.map(|c| &c.graph).unwrap_or(&fp.raw);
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
        for (slot, aid) in used_assets.into_iter().enumerate() {
            if let Some(def) = program.audio_assets.get(aid) {
                let decoded = DecodedAudioAsset {
                    frames: def.frames,
                    channels: def.channels,
                    sample_rate: def.sample_rate,
                    samples: def.samples.clone(),
                };
                let wav = encode_wav_f32(&decoded);
                let rel = staged_relative_path(entry, &def.asset_id, &wav);
                let _ = writeln!(out, "filename:{slot},{rel}");
                asset_filename_slots.insert(aid, slot);
                staged_assets.push(StagedAsset {
                    relative_path: rel,
                    bytes: wav,
                });
            }
        }
    }

    // Sliders.
    for s in &program.sliders {
        emit_slider_header(s, &mut out);
    }

    // Global names for meter probe taps.
    let global_names: Vec<String> = program
        .globals
        .iter()
        .enumerate()
        .map(|(i, _)| format!("__g_{i}"))
        .collect();

    // Compile functional sections.
    let mut init_body = String::new();
    let mut slider_body = String::new();
    let mut block_body = String::new();
    let mut sample_body = String::new();
    let mut mem_end: u64 = program
        .buffers
        .iter()
        .map(|b| b.offset.saturating_add(b.length))
        .max()
        .unwrap_or(0);

    if let Some(fp) = &program.functional {
        let owned_compiled;
        let compiled = if let Some(c) = &fp.compiled_default {
            c
        } else {
            let mut diags = Vec::new();
            owned_compiled = crate::functional::opt::compile_optimized(
                &fp.raw,
                program,
                false,
                crate::functional::DEFAULT_CHUNK_SIZE,
                &mut diags,
            )
            .expect("checked functional graph compiles");
            &owned_compiled
        };
        let secs = crate::functional::emit_jsfx::emit_sections(
            program,
            compiled,
            &global_names,
            &asset_filename_slots,
        );
        mem_end = mem_end.max(secs.mem_base.saturating_add(secs.mem_used));
        init_body.push_str(&secs.init_code);
        slider_body.push_str(&secs.slider_code);
        block_body.push_str(&secs.block_code);
        sample_body.push_str(&secs.sample_code);
    } else if let Some(midi) = &program.functional_midi {
        let (midi_init, midi_block) = crate::functional::midi_codegen::emit_jsfx_use_midi(
            program,
            midi,
            midi.jsfx_mem_base,
            false,
        );
        mem_end = mem_end.max(
            midi.jsfx_mem_base
                .saturating_add(crate::functional::midi_codegen::JSFX_USE_MIDI_MEM_SLOTS),
        );
        init_body.push_str("ext_nodenorm = 1;\n");
        init_body.push_str(&midi_init);
        block_body.push_str(&midi_block);
        // Pure `useMidi`-only plug-ins zero all audio outputs to match `emit_rust_midi_only_dsp`.
        emit_zero_sample(&out_pins, &mut sample_body);
    } else {
        // Parameter-only / no-processor effect: match native passthrough semantics.
        init_body.push_str("ext_nodenorm = 1;\n");
        emit_passthrough_sample(&in_pins, &out_pins, &mut sample_body);
    }

    // Options line (emit maxmem if needed beyond default 8M slots).
    let mut opts = Vec::new();
    let needed_mem = program.options.maxmem.unwrap_or(0).max(if mem_end > DEFAULT_JSFX_MEM_SLOTS {
        mem_end.min(MAX_MEMORY_LIMIT)
    } else {
        0
    });
    if needed_mem > 0 {
        opts.push(format!("maxmem={needed_mem}"));
    }
    if program.options.no_meter {
        opts.push("no_meter".to_string());
    }
    if let Some(hz) = program.options.gfx_hz {
        opts.push(format!("gfx_hz={hz}"));
    }
    if !opts.is_empty() {
        let _ = writeln!(out, "options:{}", opts.join(" "));
    }

    // `//#eel-no-optimize:16` sets EEL2's `OPTFLAG_NO_DENORMAL_CHECKS` so assignments use raw
    // IEEE-754 stores (`nseel_asm_assign_fast*`), preserving signed infinities and NaN to match Rust.
    if !init_body.is_empty() {
        out.push_str("\n@init\n//#eel-no-optimize:16\n");
        out.push_str(&init_body);
    }
    if !slider_body.is_empty() {
        out.push_str("\n@slider\n//#eel-no-optimize:16\n");
        out.push_str(&slider_body);
    }
    if !block_body.is_empty() {
        out.push_str("\n@block\n//#eel-no-optimize:16\n");
        out.push_str(&block_body);
    }
    if !sample_body.is_empty() {
        out.push_str("\n@sample\n//#eel-no-optimize:16\n");
        out.push_str(&sample_body);
    }

    (out, Vec::new(), staged_assets)
}

fn emit_zero_sample(out_pins: &[String], sample_body: &mut String) {
    for c in 0..out_pins.len() {
        let _ = writeln!(sample_body, "spl{c} = 0;");
    }
}

fn emit_passthrough_sample(in_pins: &[String], out_pins: &[String], sample_body: &mut String) {
    if out_pins.is_empty() {
        return;
    }
    let shared = in_pins.len().min(out_pins.len());
    for c in 0..shared {
        let _ = writeln!(sample_body, "spl{c} = spl{c};");
    }
    for c in shared..out_pins.len() {
        let _ = writeln!(sample_body, "spl{c} = 0;");
    }
}

fn resolve_pins(program: &Program) -> (Vec<String>, Vec<String>) {
    let inputs = if let Some(buses) = &program.meta.buses
        && let Some(in_buses) = &buses.inputs
    {
        in_buses.iter().flat_map(|b| b.channels.iter().cloned()).collect()
    } else if let Some(ins) = &program.meta.inputs {
        ins.clone()
    } else {
        vec!["L".to_string(), "R".to_string()]
    };
    let outputs = if let Some(buses) = &program.meta.buses
        && let Some(out_buses) = &buses.outputs
    {
        out_buses.iter().flat_map(|b| b.channels.iter().cloned()).collect()
    } else if let Some(outs) = &program.meta.outputs {
        outs.clone()
    } else {
        vec!["L".to_string(), "R".to_string()]
    };
    (inputs, outputs)
}

fn fmt_num(v: f64) -> String {
    if v == 0.0 {
        "0".to_string()
    } else if v.is_finite() && v == v.trunc() && v.abs() < 1e15 {
        format!("{}", v as i64)
    } else {
        format!("{v}")
    }
}

fn emit_slider_header(s: &Slider, out: &mut String) {
    let prefix = if s.hidden { "-" } else { "" };
    if !s.choices.is_empty() {
        let choices = s.choices.join(",");
        let def = fmt_num(s.default);
        let lo = fmt_num(s.min);
        let hi = fmt_num(s.max);
        let _ = writeln!(
            out,
            "slider{}:{def}<{lo},{hi},1{{{choices}}}>{prefix}{}",
            s.number, s.name
        );
    } else {
        let def = fmt_num(s.default);
        let lo = fmt_num(s.min);
        let hi = fmt_num(s.max);
        let step_part = match s.curve {
            Curve::Linear => fmt_num(s.step),
            Curve::Log(Some(center)) => format!("{}:log={}", fmt_num(s.step), fmt_num(center)),
            Curve::Log(None) => format!("{}:log", fmt_num(s.step)),
            Curve::Sqr(Some(exp)) => format!("{}:sqr={}", fmt_num(s.step), fmt_num(exp)),
            Curve::Sqr(None) => format!("{}:sqr", fmt_num(s.step)),
        };
        let _ = writeln!(
            out,
            "slider{}:{def}<{lo},{hi},{step_part}>{prefix}{}",
            s.number, s.name
        );
    }
}
