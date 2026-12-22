//! Execution engine for diagnostics, descriptors, and behavioral suites (Rust + JSFX parity).

use std::collections::{BTreeMap, HashMap};
use std::fmt::Write as _;
use std::fs;
use std::io::Write as _;
use std::path::Path;
use std::process::{Command, Stdio};
use std::sync::{Arc, Mutex};

use gedk_fx_compiler::{
    Compiled, CompiledNativeDsp, MemoryModules, NativeDspOptions, NativePersistedDefault, Severity,
    check_program,
};

use crate::schema::*;

pub const SUPPORTED_CAPABILITIES: &[&str] = &["core", "dsp", "midi"];

pub fn is_supported_capability(cap: &str) -> bool {
    SUPPORTED_CAPABILITIES.contains(&cap)
}

#[derive(Debug, Default, Clone)]
pub struct Counts {
    pub passed: usize,
    pub failed: usize,
    pub skipped: usize,
}

impl Counts {
    pub fn total(&self) -> usize {
        self.passed + self.failed + self.skipped
    }
}

#[derive(Debug, Clone)]
pub struct Failure {
    pub suite: String,
    pub id: String,
    pub capability: String,
    pub reason: String,
}

#[derive(Debug, Default, Clone)]
pub struct SuiteReport {
    pub by_capability: BTreeMap<String, Counts>,
    pub totals: Counts,
}

impl SuiteReport {
    fn record_pass(&mut self, cap: &str) {
        self.totals.passed += 1;
        self.by_capability.entry(cap.to_string()).or_default().passed += 1;
    }
    fn record_fail(&mut self, cap: &str) {
        self.totals.failed += 1;
        self.by_capability.entry(cap.to_string()).or_default().failed += 1;
    }
    fn record_skip(&mut self, cap: &str) {
        self.totals.skipped += 1;
        self.by_capability.entry(cap.to_string()).or_default().skipped += 1;
    }
}

#[derive(Debug, Default, Clone)]
pub struct ConformanceReport {
    pub diagnostics: SuiteReport,
    pub descriptors: SuiteReport,
    pub behavioral: SuiteReport,
    pub failures: Vec<Failure>,
}

impl ConformanceReport {
    pub fn total_passed(&self) -> usize {
        self.diagnostics.totals.passed
            + self.descriptors.totals.passed
            + self.behavioral.totals.passed
    }
    pub fn total_failed(&self) -> usize {
        self.diagnostics.totals.failed
            + self.descriptors.totals.failed
            + self.behavioral.totals.failed
    }
    pub fn total_skipped(&self) -> usize {
        self.diagnostics.totals.skipped
            + self.descriptors.totals.skipped
            + self.behavioral.totals.skipped
    }

    pub fn format_summary(&self) -> String {
        let mut out = String::new();
        for (name, rep) in [
            ("diagnostics", &self.diagnostics),
            ("descriptors", &self.descriptors),
            ("behavioral", &self.behavioral),
        ] {
            let _ = writeln!(
                out,
                "suite={name}: passed={} failed={} skipped={} total={}",
                rep.totals.passed,
                rep.totals.failed,
                rep.totals.skipped,
                rep.totals.total()
            );
            for (cap, c) in &rep.by_capability {
                let _ = writeln!(
                    out,
                    "  capability={cap}: passed={} failed={} skipped={}",
                    c.passed, c.failed, c.skipped
                );
            }
        }
        let _ = writeln!(
            out,
            "TOTAL: passed={} failed={} skipped={} total={}",
            self.total_passed(),
            self.total_failed(),
            self.total_skipped(),
            self.total_passed() + self.total_failed() + self.total_skipped()
        );
        if !self.failures.is_empty() {
            out.push_str("\nFAILURES:\n");
            for f in &self.failures {
                let _ = writeln!(out, "  [{} / {} / {}] {}", f.suite, f.capability, f.id, f.reason);
            }
        }
        out
    }
}

pub struct RunOptions {
    pub filter: Option<String>,
    pub jobs: usize,
}

impl Default for RunOptions {
    fn default() -> Self {
        let jobs = std::thread::available_parallelism()
            .map(|n| n.get())
            .unwrap_or(4);
        Self { filter: None, jobs }
    }
}

pub fn run_all(suite_dir: &Path, opts: &RunOptions) -> Result<ConformanceReport, String> {
    let loaded = load_suites(suite_dir)?;
    let mut report = ConformanceReport::default();

    // 1. Diagnostics suite
    for case in &loaded.diagnostics {
        if let Some(f) = &opts.filter
            && !case.id.contains(f.as_str())
        {
            continue;
        }
        if !is_supported_capability(&case.capability) {
            report.diagnostics.record_skip(&case.capability);
            continue;
        }
        match run_diagnostic_case(case) {
            Ok(()) => report.diagnostics.record_pass(&case.capability),
            Err(reason) => {
                report.diagnostics.record_fail(&case.capability);
                report.failures.push(Failure {
                    suite: "diagnostics".to_string(),
                    id: case.id.clone(),
                    capability: case.capability.clone(),
                    reason,
                });
            }
        }
    }

    // 2. Descriptors suite
    for case in &loaded.descriptors {
        if let Some(f) = &opts.filter
            && !case.id.contains(f.as_str())
        {
            continue;
        }
        if !is_supported_capability(&case.capability) {
            report.descriptors.record_skip(&case.capability);
            continue;
        }
        match run_descriptor_case(case) {
            Ok(()) => report.descriptors.record_pass(&case.capability),
            Err(reason) => {
                report.descriptors.record_fail(&case.capability);
                report.failures.push(Failure {
                    suite: "descriptors".to_string(),
                    id: case.id.clone(),
                    capability: case.capability.clone(),
                    reason,
                });
            }
        }
    }

    // 3. Behavioral suite (parallel compile + ysfx execution, batched rustc compilation)
    let mut active_beh: Vec<&BehavioralCase> = Vec::new();
    for case in &loaded.behavioral {
        if let Some(f) = &opts.filter
            && !case.id.contains(f.as_str())
        {
            continue;
        }
        if !is_supported_capability(&case.capability) {
            report.behavioral.record_skip(&case.capability);
            continue;
        }
        active_beh.push(case);
    }

    let ordered = run_behavioral_suite(&active_beh, opts.jobs);
    for (id, cap, res) in ordered {
        match res {
            Ok(()) => report.behavioral.record_pass(&cap),
            Err(reason) => {
                report.behavioral.record_fail(&cap);
                report.failures.push(Failure {
                    suite: "behavioral".to_string(),
                    id,
                    capability: cap,
                    reason,
                });
            }
        }
    }

    Ok(report)
}

fn build_memory_modules(modules: &BTreeMap<String, String>) -> MemoryModules {
    let mut mem = MemoryModules::new();
    for (id, text) in modules {
        mem.insert(id, text);
    }
    mem
}

// ---------------------------------------------------------------------------
// Diagnostics suite
// ---------------------------------------------------------------------------

fn run_diagnostic_case(case: &DiagnosticCase) -> Result<(), String> {
    let mem = build_memory_modules(&case.modules);
    let diags = match check_program(&case.entry, &mem) {
        Err(d) => d,
        Ok(checked) => match case.target.as_str() {
            "jsfx" => match checked.emit_jsfx() {
                Err(d) => d,
                Ok(c) => c.warnings,
            },
            "rust" => match checked.emit_native_dsp(&NativeDspOptions::default()) {
                Err(d) => d,
                Ok(c) => c.warnings,
            },
            _ => checked.warnings().to_vec(),
        },
    };

    let expected_sev = match case.expected_severity.as_str() {
        "error" => Severity::Error,
        "warning" => Severity::Warning,
        other => return Err(format!("unknown expectedSeverity `{other}`")),
    };

    for expected_code in &case.expected_codes {
        let found = diags.iter().any(|d| {
            d.severity == expected_sev && d.code.as_deref() == Some(expected_code.as_str())
        });
        if !found {
            let actual: Vec<String> = diags.iter().map(|d| format!("{d}")).collect();
            return Err(format!(
                "expected {:?} diagnostic code `{expected_code}`, got: [{}]",
                expected_sev,
                actual.join("; ")
            ));
        }
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// Descriptors suite
// ---------------------------------------------------------------------------

fn run_descriptor_case(case: &DescriptorCase) -> Result<(), String> {
    let mem = build_memory_modules(&case.modules);
    let checked = check_program(&case.entry, &mem).map_err(|d| {
        format!(
            "check_program failed: {}",
            d.iter()
                .map(|x| x.to_string())
                .collect::<Vec<_>>()
                .join("; ")
        )
    })?;
    let dsp = checked
        .emit_native_dsp(&NativeDspOptions::default())
        .map_err(|d| {
            format!(
                "emit_native_dsp failed: {}",
                d.iter()
                    .map(|x| x.to_string())
                    .collect::<Vec<_>>()
                    .join("; ")
            )
        })?;
    let exp = &case.expected;
    if dsp.meta.name != exp.name {
        return Err(format!("name mismatch: got {:?}, expected {:?}", dsp.meta.name, exp.name));
    }
    if dsp.meta.input_names != exp.inputs {
        return Err(format!(
            "inputs mismatch: got {:?}, expected {:?}",
            dsp.meta.input_names, exp.inputs
        ));
    }
    if dsp.meta.output_names != exp.outputs {
        return Err(format!(
            "outputs mismatch: got {:?}, expected {:?}",
            dsp.meta.output_names, exp.outputs
        ));
    }
    if let Some([ew, eh]) = exp.gfx_size {
        if dsp.meta.gfx_size != Some((ew, eh)) {
            return Err(format!(
                "gfxSize mismatch: got {:?}, expected Some(({ew}, {eh}))",
                dsp.meta.gfx_size
            ));
        }
    }
    if let Some(ep) = &exp.panel_sizes {
        let got_ps = dsp.meta.panel_sizes;
        let want_ps = Some(gedk_fx_compiler::PanelSizes {
            sm: (ep.sm[0], ep.sm[1]),
            md: (ep.md[0], ep.md[1]),
            lg: (ep.lg[0], ep.lg[1]),
        });
        if got_ps != want_ps {
            return Err(format!(
                "panelSizes mismatch: got {got_ps:?}, expected {want_ps:?}"
            ));
        }
    }
    if dsp.params.len() != exp.params.len() {
        return Err(format!(
            "params count mismatch: got {}, expected {}",
            dsp.params.len(),
            exp.params.len()
        ));
    }
    for (got, want) in dsp.params.iter().zip(exp.params.iter()) {
        if got.id != want.id {
            return Err(format!("param id mismatch: got {:?}, expected {:?}", got.id, want.id));
        }
        if got.wire_id != want.wire_id {
            return Err(format!(
                "param `{}` wireId mismatch: got {}, expected {}",
                got.id, got.wire_id, want.wire_id
            ));
        }
        if got.group != want.group {
            return Err(format!(
                "param `{}` group mismatch: got {:?}, expected {:?}",
                got.id, got.group, want.group
            ));
        }
        if got.name != want.name {
            return Err(format!(
                "param `{}` name mismatch: got {:?}, expected {:?}",
                got.id, got.name, want.name
            ));
        }
        if got.unit != want.unit {
            return Err(format!(
                "param `{}` unit mismatch: got {:?}, expected {:?}",
                got.id, got.unit, want.unit
            ));
        }
        if (got.default - want.default).abs() > 1e-9
            || (got.min - want.min).abs() > 1e-9
            || (got.max - want.max).abs() > 1e-9
            || (got.step - want.step).abs() > 1e-9
        {
            return Err(format!(
                "param `{}` range mismatch: got ({}, {}, {}, {}), expected ({}, {}, {}, {})",
                got.id, got.default, got.min, got.max, got.step, want.default, want.min, want.max, want.step
            ));
        }
        if got.labels != want.choices || got.hidden != want.hidden {
            return Err(format!(
                "param `{}` choices/hidden mismatch: got ({:?}, {}), expected ({:?}, {})",
                got.id, got.labels, got.hidden, want.choices, want.hidden
            ));
        }
    }

    if dsp.persisted_states.len() != exp.persisted_states.len() {
        return Err(format!(
            "persistedStates count mismatch: got {}, expected {}",
            dsp.persisted_states.len(),
            exp.persisted_states.len()
        ));
    }
    for (got, want) in dsp.persisted_states.iter().zip(exp.persisted_states.iter()) {
        let got_kind = match &got.default {
            NativePersistedDefault::Number(_) => "number",
            NativePersistedDefault::Bool(_) => "boolean",
            NativePersistedDefault::String(_) => "string",
            NativePersistedDefault::NumberArray(_) => "numberArray",
        };
        if got.key != want.key || got_kind != want.kind {
            return Err(format!(
                "persistedState mismatch: got ({:?}, {got_kind}), expected ({:?}, {})",
                got.key, want.key, want.kind
            ));
        }
    }

    if dsp.meters.len() != exp.meters.len() {
        return Err(format!(
            "meters count mismatch: got {}, expected {}",
            dsp.meters.len(),
            exp.meters.len()
        ));
    }
    for (got, want) in dsp.meters.iter().zip(exp.meters.iter()) {
        if got.name != want.name
            || (got.min - want.min).abs() > 1e-9
            || (got.max - want.max).abs() > 1e-9
        {
            return Err(format!(
                "meter mismatch: got ({:?}, {}, {}), expected ({:?}, {}, {})",
                got.name, got.min, got.max, want.name, want.min, want.max
            ));
        }
    }

    if dsp.display_buffers.len() != exp.display_buffers.len() {
        return Err(format!(
            "displayBuffers count mismatch: got {}, expected {}",
            dsp.display_buffers.len(),
            exp.display_buffers.len()
        ));
    }
    for (got, want) in dsp.display_buffers.iter().zip(exp.display_buffers.iter()) {
        if got.name != want.name || got.length != want.length {
            return Err(format!(
                "displayBuffer mismatch: got ({:?}, {}), expected ({:?}, {})",
                got.name, got.length, want.name, want.length
            ));
        }
    }

    Ok(())
}

// ---------------------------------------------------------------------------
// Behavioral suite (Rust + JSFX dual-target execution and parity)
// ---------------------------------------------------------------------------

struct RateResult {
    outputs: Vec<Vec<f64>>,
    midi_out: Vec<MidiEventSpec>,
    pdc_delay: f64,
    ext_tail_size: f64,
    gain_reduction_db: f64,
}

fn eval_rates(case: &BehavioralCase) -> Vec<f64> {
    let mut rates = vec![case.sample_rate];
    for &r in &case.sample_rates {
        if !rates.iter().any(|&x| (x - r).abs() < 1e-9) {
            rates.push(r);
        }
    }
    rates
}

pub fn generate_inputs(case: &BehavioralCase, sample_rate: f64) -> Result<(Vec<Vec<f64>>, usize), String> {
    if let Some(inputs) = &case.inputs {
        let frames = inputs
            .first()
            .map(Vec::len)
            .or_else(|| {
                case.expected_outputs
                    .as_ref()
                    .and_then(|e| e.first())
                    .map(Vec::len)
            })
            .unwrap_or(0);
        return Ok((inputs.clone(), frames));
    }
    let Some(stim) = &case.stimulus else {
        return Err("case must specify either `inputs` or `stimulus`".to_string());
    };
    let frames = match (stim.frames, stim.duration_ms) {
        (Some(f), None) if f > 0 => f,
        (None, Some(ms)) if ms.is_finite() && ms > 0.0 => {
            ((ms * sample_rate / 1000.0).ceil() as usize).max(1)
        }
        _ => return Err("stimulus must specify exactly one positive `frames` or `durationMs`".to_string()),
    };
    let mut out = Vec::with_capacity(stim.channels.len());
    for ch_gen in &stim.channels {
        let mut ch = vec![0.0_f64; frames];
        match *ch_gen {
            ChannelGenerator::Silence => {}
            ChannelGenerator::Impulse { amplitude, offset } => {
                if offset < frames {
                    ch[offset] = amplitude;
                }
            }
            ChannelGenerator::Step { amplitude, offset } => {
                for s in ch.iter_mut().skip(offset.min(frames)) {
                    *s = amplitude;
                }
            }
            ChannelGenerator::Sine {
                freq_hz,
                amplitude,
                phase_rad,
            } => {
                let omega = 2.0 * std::f64::consts::PI * freq_hz / sample_rate;
                for (n, s) in ch.iter_mut().enumerate() {
                    *s = amplitude * (omega * (n as f64) + phase_rad).sin();
                }
            }
            ChannelGenerator::Noise { seed, amplitude } => {
                let mut state = seed.clamp(1, 2_147_483_646) as u64;
                for s in ch.iter_mut() {
                    state = (state * 48271) % 2_147_483_647;
                    *s = amplitude * (state as f64 / 1_073_741_823.5 - 1.0);
                }
            }
        }
        out.push(ch);
    }
    Ok((out, frames))
}

struct PreparedBehavioral<'a> {
    idx: usize,
    case: &'a BehavioralCase,
    jsfx_compiled: Compiled,
    rust_compiled: CompiledNativeDsp,
    param_idx_by_id: HashMap<String, (usize, u32)>,
    rate_inputs: Vec<(f64, Vec<Vec<f64>>, usize)>,
}

fn prepare_behavioral_case<'a>(
    idx: usize,
    case: &'a BehavioralCase,
) -> Result<PreparedBehavioral<'a>, String> {
    let mem = build_memory_modules(&case.modules);
    let checked = check_program(&case.entry, &mem).map_err(|d| {
        format!(
            "check_program failed: {}",
            d.iter()
                .map(|x| x.to_string())
                .collect::<Vec<_>>()
                .join("; ")
        )
    })?;
    let jsfx_compiled = checked.emit_jsfx().map_err(|d| {
        format!(
            "emit_jsfx failed: {}",
            d.iter()
                .map(|x| x.to_string())
                .collect::<Vec<_>>()
                .join("; ")
        )
    })?;
    let rust_compiled = checked
        .emit_native_dsp(&NativeDspOptions::default())
        .map_err(|d| {
            format!(
                "emit_native_dsp failed: {}",
                d.iter()
                    .map(|x| x.to_string())
                    .collect::<Vec<_>>()
                    .join("; ")
            )
        })?;

    let rates = eval_rates(case);
    let mut param_idx_by_id: HashMap<String, (usize, u32)> =
        HashMap::with_capacity(rust_compiled.params.len());
    for p in &rust_compiled.params {
        param_idx_by_id.insert(p.id.clone(), (p.index, p.number as u32));
    }

    for k in case.params.keys() {
        if !param_idx_by_id.contains_key(k.as_str()) {
            return Err(format!("unknown param `{k}` in `params`"));
        }
    }
    for e in &case.param_script {
        if !param_idx_by_id.contains_key(e.param.as_str()) {
            return Err(format!("unknown param `{}` in `paramScript`", e.param));
        }
    }

    let mut rate_inputs: Vec<(f64, Vec<Vec<f64>>, usize)> = Vec::with_capacity(rates.len());
    for &sr in &rates {
        let (inputs, frames) = generate_inputs(case, sr)?;
        for e in &case.param_script {
            if e.frame >= frames {
                return Err(format!(
                    "paramScript frame {} >= totalFrames {frames} at sr={sr}",
                    e.frame
                ));
            }
        }
        rate_inputs.push((sr, inputs, frames));
    }

    Ok(PreparedBehavioral {
        idx,
        case,
        jsfx_compiled,
        rust_compiled,
        param_idx_by_id,
        rate_inputs,
    })
}

fn verify_behavioral_results(
    prep: &PreparedBehavioral<'_>,
    rust_results: &[RateResult],
    jsfx_results: &[RateResult],
) -> Result<(), String> {
    let case = prep.case;
    let rust_compiled = &prep.rust_compiled;
    let rate_inputs = &prep.rate_inputs;

    // Verify expectations and cross-target parity at every sample rate.
    for (r_idx, ((sr, _, frames), (rs, js))) in rate_inputs
        .iter()
        .zip(rust_results.iter().zip(jsfx_results.iter()))
        .enumerate()
    {
        let is_primary = r_idx == 0;
        let num_out = rust_compiled.meta.num_outputs;

        if rs.outputs.len() != num_out || js.outputs.len() != num_out {
            return Err(format!(
                "sr={sr}: output channel count mismatch rust={} jsfx={} expected={num_out}",
                rs.outputs.len(),
                js.outputs.len()
            ));
        }

        // Cross-target sample parity (every rate).
        for ch in 0..num_out {
            if rs.outputs[ch].len() != *frames || js.outputs[ch].len() != *frames {
                return Err(format!(
                    "sr={sr} ch={ch}: frame count mismatch rust={} jsfx={} expected={frames}",
                    rs.outputs[ch].len(),
                    js.outputs[ch].len()
                ));
            }
            for i in 0..*frames {
                let a = rs.outputs[ch][i];
                let b = js.outputs[ch][i];
                if !samples_match(a, b, case.tolerance) {
                    return Err(format!(
                        "sr={sr} ch={ch} frame={i}: Rust/JSFX parity mismatch rust={a} jsfx={b} diff={} tol={}",
                        (a - b).abs(),
                        case.tolerance
                    ));
                }
            }
        }

        // Literal expectedOutputs (primary sample rate only).
        if is_primary
            && let Some(expected) = &case.expected_outputs
        {
            if expected.len() != num_out {
                return Err(format!(
                    "expectedOutputs channel count {} != {num_out}",
                    expected.len()
                ));
            }
            for (ch, exp_ch) in expected.iter().enumerate() {
                if exp_ch.len() != rs.outputs[ch].len() {
                    return Err(format!(
                        "sr={sr} ch={ch}: expectedOutputs len {} != rendered len {}",
                        exp_ch.len(),
                        rs.outputs[ch].len()
                    ));
                }
                for (i, &want) in exp_ch.iter().enumerate() {
                    let got_rs = rs.outputs[ch][i];
                    let got_js = js.outputs[ch][i];
                    if !samples_match(got_rs, want, case.tolerance) {
                        return Err(format!(
                            "sr={sr} ch={ch} frame={i}: Rust output {got_rs} != expected {want} (tol={})",
                            case.tolerance
                        ));
                    }
                    if !samples_match(got_js, want, case.tolerance) {
                        return Err(format!(
                            "sr={sr} ch={ch} frame={i}: JSFX output {got_js} != expected {want} (tol={})",
                            case.tolerance
                        ));
                    }
                }
            }
        }

        // expectedProperties (every sample rate, checked on both Rust and JSFX!).
        if let Some(props) = &case.expected_properties {
            check_properties("rust", *sr, &rs.outputs, props)?;
            check_properties("jsfx", *sr, &js.outputs, props)?;
        }

        // expectedMidiOut (primary sample rate only).
        if is_primary
            && let Some(exp_midi) = &case.expected_midi_out
        {
            if rs.midi_out != *exp_midi {
                return Err(format!(
                    "Rust MIDI out mismatch: got {:?}, expected {:?}",
                    rs.midi_out, exp_midi
                ));
            }
            if js.midi_out != *exp_midi {
                return Err(format!(
                    "JSFX MIDI out mismatch: got {:?}, expected {:?}",
                    js.midi_out, exp_midi
                ));
            }
        }

        // expectedReport (primary sample rate only).
        if is_primary
            && let Some(exp_rep) = &case.expected_report
        {
            if let Some(lat) = exp_rep.latency_samples {
                if (rs.pdc_delay - lat).abs() > 1e-6 {
                    return Err(format!(
                        "Rust latencySamples mismatch: got {}, expected {lat}",
                        rs.pdc_delay
                    ));
                }
                if (js.pdc_delay - lat).abs() > 1e-6 {
                    return Err(format!(
                        "JSFX latencySamples mismatch: got {}, expected {lat}",
                        js.pdc_delay
                    ));
                }
            }
            if let Some(tail) = exp_rep.tail_samples {
                if (rs.ext_tail_size - tail).abs() > 1e-6 {
                    return Err(format!(
                        "Rust tailSamples mismatch: got {}, expected {tail}",
                        rs.ext_tail_size
                    ));
                }
                if (js.ext_tail_size - tail).abs() > 1e-6 {
                    return Err(format!(
                        "JSFX tailSamples mismatch: got {}, expected {tail}",
                        js.ext_tail_size
                    ));
                }
            }
            if let Some(gr) = exp_rep.gain_reduction_db {
                if (rs.gain_reduction_db - gr).abs() > case.tolerance {
                    return Err(format!(
                        "Rust gainReductionDb mismatch: got {}, expected {gr}",
                        rs.gain_reduction_db
                    ));
                }
                if (js.gain_reduction_db - gr).abs() > case.tolerance {
                    return Err(format!(
                        "JSFX gainReductionDb mismatch: got {}, expected {gr}",
                        js.gain_reduction_db
                    ));
                }
            }
        }
    }

    Ok(())
}

fn run_behavioral_suite(
    cases: &[&BehavioralCase],
    jobs: usize,
) -> Vec<(String, String, Result<(), String>)> {
    if cases.is_empty() {
        return Vec::new();
    }
    let num_workers = jobs.max(1).min(cases.len());

    // Phase 1: Compile .gedk -> JSFX + Rust and prepare stimuli in parallel.
    let next_idx = Arc::new(Mutex::new(0usize));
    let prep_results: Arc<Mutex<Vec<(usize, Result<PreparedBehavioral<'_>, String>)>>> =
        Arc::new(Mutex::new(Vec::with_capacity(cases.len())));

    std::thread::scope(|s| {
        for _ in 0..num_workers {
            let next_idx = Arc::clone(&next_idx);
            let prep_results = Arc::clone(&prep_results);
            s.spawn(move || loop {
                let idx = {
                    let mut g = next_idx.lock().unwrap();
                    let cur = *g;
                    if cur >= cases.len() {
                        break;
                    }
                    *g = cur + 1;
                    cur
                };
                let res = prepare_behavioral_case(idx, cases[idx]);
                prep_results.lock().unwrap().push((idx, res));
            });
        }
    });

    let mut prep_vec = std::mem::take(&mut *prep_results.lock().unwrap());
    prep_vec.sort_by_key(|(idx, _)| *idx);

    let mut final_outcomes: Vec<Option<Result<(), String>>> = vec![None; cases.len()];
    let mut prepared: Vec<PreparedBehavioral<'_>> = Vec::with_capacity(cases.len());
    for (idx, res) in prep_vec {
        match res {
            Ok(p) => prepared.push(p),
            Err(e) => final_outcomes[idx] = Some(Err(e)),
        }
    }

    if !prepared.is_empty() {
        // Phase 2: Execute batched Rust compilation+execution and JSFX tasks through a single
        // worker pool bounded by `num_workers` (`RunOptions::jobs`).
        let rust_batches = build_rust_batches(&prepared, num_workers);
        enum Phase2Task {
            RustBatch(usize),
            JsfxCase(usize),
        }
        let mut task_queue: Vec<Phase2Task> =
            Vec::with_capacity(rust_batches.len() + prepared.len());
        for batch_idx in 0..rust_batches.len() {
            task_queue.push(Phase2Task::RustBatch(batch_idx));
        }
        for case_idx in 0..prepared.len() {
            task_queue.push(Phase2Task::JsfxCase(case_idx));
        }

        let next_task = Arc::new(Mutex::new(0usize));
        let rust_results: Arc<Mutex<Vec<Option<Result<Vec<RateResult>, String>>>>> =
            Arc::new(Mutex::new((0..prepared.len()).map(|_| None).collect()));
        let jsfx_results: Arc<Mutex<Vec<Option<Result<Vec<RateResult>, String>>>>> =
            Arc::new(Mutex::new((0..prepared.len()).map(|_| None).collect()));
        let worker_count = num_workers.min(task_queue.len().max(1));

        std::thread::scope(|s| {
            for _ in 0..worker_count {
                let next_task = Arc::clone(&next_task);
                let rust_results = Arc::clone(&rust_results);
                let jsfx_results = Arc::clone(&jsfx_results);
                let prep_ref = &prepared;
                let batches_ref = &rust_batches;
                let queue_ref = &task_queue;
                s.spawn(move || loop {
                    let task_idx = {
                        let mut g = next_task.lock().unwrap();
                        let cur = *g;
                        if cur >= queue_ref.len() {
                            break;
                        }
                        *g = cur + 1;
                        cur
                    };
                    match queue_ref[task_idx] {
                        Phase2Task::RustBatch(batch_idx) => {
                            let (opt_level, indices) = &batches_ref[batch_idx];
                            let slice_refs: Vec<&PreparedBehavioral<'_>> =
                                indices.iter().map(|&i| &prep_ref[i]).collect();
                            let res = match run_rust_dsp_crate_chunk(&slice_refs, *opt_level) {
                                Ok(v) => v,
                                Err(_) => slice_refs
                                    .iter()
                                    .map(|p| {
                                        run_rust_dsp(
                                            &p.rust_compiled,
                                            p.case,
                                            &p.param_idx_by_id,
                                            &p.rate_inputs,
                                        )
                                    })
                                    .collect(),
                            };
                            let mut guard = rust_results.lock().unwrap();
                            for (&orig_idx, r) in indices.iter().zip(res.into_iter()) {
                                guard[orig_idx] = Some(r);
                            }
                        }
                        Phase2Task::JsfxCase(i) => {
                            let p = &prep_ref[i];
                            let res = run_jsfx_dsp(
                                &p.jsfx_compiled,
                                p.rust_compiled.meta.num_outputs,
                                p.case,
                                &p.param_idx_by_id,
                                &p.rate_inputs,
                            );
                            jsfx_results.lock().unwrap()[i] = Some(res);
                        }
                    }
                });
            }
        });

        let rust_vec = std::mem::take(&mut *rust_results.lock().unwrap());
        let jsfx_vec = std::mem::take(&mut *jsfx_results.lock().unwrap());
        for (prep, (rs_opt, js_opt)) in prepared
            .iter()
            .zip(rust_vec.into_iter().zip(jsfx_vec.into_iter()))
        {
            let outcome = match (rs_opt.unwrap(), js_opt.unwrap()) {
                (Ok(rs), Ok(js)) => verify_behavioral_results(prep, &rs, &js),
                (Err(e), _) => Err(e),
                (_, Err(e)) => Err(e),
            };
            final_outcomes[prep.idx] = Some(outcome);
        }
    }

    cases
        .iter()
        .enumerate()
        .map(|(idx, c)| {
            (
                c.id.clone(),
                c.capability.clone(),
                final_outcomes[idx]
                    .take()
                    .unwrap_or_else(|| Err("internal error: missing behavioral outcome".to_string())),
            )
        })
        .collect()
}

pub fn samples_match(a: f64, b: f64, tol: f64) -> bool {
    if a.is_nan() && b.is_nan() {
        return true;
    }
    if a.is_infinite() && b.is_infinite() && a.signum() == b.signum() {
        return true;
    }
    a.is_finite() && b.is_finite() && (a - b).abs() <= tol
}

// ---------------------------------------------------------------------------
// Property assertions (`expectedProperties`)
// ---------------------------------------------------------------------------

pub fn check_properties(
    target: &str,
    sample_rate: f64,
    outputs: &[Vec<f64>],
    props: &[ChannelProperties],
) -> Result<(), String> {
    if props.len() > outputs.len() {
        return Err(format!(
            "{target} sr={sample_rate}: expectedProperties has {} entries but only {} output channels",
            props.len(),
            outputs.len()
        ));
    }
    for (ch, prop) in props.iter().enumerate() {
        let x = &outputs[ch];
        if prop.all_finite == Some(true) {
            if let Some((i, &v)) = x.iter().enumerate().find(|(_, v)| !v.is_finite()) {
                return Err(format!(
                    "{target} sr={sample_rate} ch={ch}: non-finite sample {v} at frame {i}"
                ));
            }
        }
        if let Some(max_peak) = prop.peak_abs_max {
            let peak = x.iter().fold(0.0_f64, |acc, &v| acc.max(v.abs()));
            if !peak.is_finite() || peak > max_peak {
                return Err(format!(
                    "{target} sr={sample_rate} ch={ch}: peakAbsMax {peak} > {max_peak}"
                ));
            }
        }
        if let Some(rms_spec) = &prop.rms {
            let start = rms_spec.start_frame.unwrap_or(0).min(x.len());
            let end = rms_spec.end_frame.unwrap_or(x.len()).min(x.len());
            let slice = &x[start..end];
            let rms = if slice.is_empty() {
                0.0
            } else {
                let sum_sq: f64 = slice.iter().map(|&v| v * v).sum();
                (sum_sq / slice.len() as f64).sqrt()
            };
            if let Some(lo) = rms_spec.min
                && (!rms.is_finite() || rms < lo)
            {
                return Err(format!(
                    "{target} sr={sample_rate} ch={ch}: rms {rms} < min {lo} (window {start}..{end})"
                ));
            }
            if let Some(hi) = rms_spec.max
                && (!rms.is_finite() || rms > hi)
            {
                return Err(format!(
                    "{target} sr={sample_rate} ch={ch}: rms {rms} > max {hi} (window {start}..{end})"
                ));
            }
        }
        if let Some(dc_max) = prop.dc_abs_max {
            let mean = if x.is_empty() {
                0.0
            } else {
                x.iter().sum::<f64>() / x.len() as f64
            };
            if !mean.is_finite() || mean.abs() > dc_max {
                return Err(format!(
                    "{target} sr={sample_rate} ch={ch}: |dc| {} > {dc_max}",
                    mean.abs()
                ));
            }
        }
        if let Some(fund) = &prop.fundamental_hz {
            let start = match (fund.start_frame, fund.skip_ms) {
                (Some(f), None) => f,
                (None, Some(ms)) => (ms * sample_rate / 1000.0).ceil() as usize,
                (None, None) => 0,
                (Some(_), Some(_)) => {
                    return Err("fundamentalHz cannot set both startFrame and skipMs".to_string());
                }
            }
            .min(x.len());
            let end = fund.end_frame.unwrap_or(x.len()).min(x.len());
            let measured = measure_fundamental_hz(&x[start..end], sample_rate, fund.target_hz)
                .ok_or_else(|| {
                    format!(
                        "{target} sr={sample_rate} ch={ch}: could not measure fundamentalHz around {} Hz",
                        fund.target_hz
                    )
                })?;
            let cents = (1200.0 * (measured / fund.target_hz).log2()).abs();
            if !cents.is_finite() || cents > fund.cents_tolerance {
                return Err(format!(
                    "{target} sr={sample_rate} ch={ch}: fundamentalHz measured {measured:.3} Hz vs target {:.3} Hz ({cents:.2} cents > tol {:.2})",
                    fund.target_hz, fund.cents_tolerance
                ));
            }
        }
        if let Some(sa) = &prop.silent_after {
            let start = match (sa.frame, sa.ms) {
                (Some(f), None) => f,
                (None, Some(ms)) => (ms * sample_rate / 1000.0).ceil() as usize,
                _ => {
                    return Err("silentAfter must set exactly one of frame or ms".to_string());
                }
            };
            for (i, &v) in x.iter().enumerate().skip(start) {
                if !v.is_finite() || v.abs() > sa.threshold {
                    return Err(format!(
                        "{target} sr={sample_rate} ch={ch}: silentAfter failed at frame {i} (start={start}): |{v}| > {}",
                        sa.threshold
                    ));
                }
            }
        }
        if let Some(mc) = &prop.matches_channel {
            let other = outputs.get(mc.channel).ok_or_else(|| {
                format!(
                    "{target} sr={sample_rate} ch={ch}: matchesChannel references out-of-range channel {}",
                    mc.channel
                )
            })?;
            for (i, (&a, &b)) in x.iter().zip(other.iter()).enumerate() {
                if !samples_match(a, b, mc.tolerance) {
                    return Err(format!(
                        "{target} sr={sample_rate} ch={ch} vs ch={} frame={i}: {a} vs {b} (diff={} > tol={})",
                        mc.channel,
                        (a - b).abs(),
                        mc.tolerance
                    ));
                }
            }
        }
    }
    Ok(())
}

pub fn measure_fundamental_hz(samples: &[f64], sample_rate: f64, target_hz: f64) -> Option<f64> {
    let n = samples.len();
    if n < 4 || target_hz <= 0.0 || !sample_rate.is_finite() {
        return None;
    }
    let mean = samples.iter().sum::<f64>() / n as f64;
    let centered: Vec<f64> = samples.iter().map(|&v| v - mean).collect();

    let expected_lag = sample_rate / target_hz;
    let min_lag = ((expected_lag * 0.85).floor() as usize).max(1);
    let max_lag = ((expected_lag * 1.15).ceil() as usize).min(n.saturating_sub(2));
    if min_lag > max_lag {
        return None;
    }

    let corr = |lag: usize| -> f64 {
        let len = n - lag;
        let mut num = 0.0_f64;
        let mut e0 = 0.0_f64;
        let mut e1 = 0.0_f64;
        for i in 0..len {
            let a = centered[i];
            let b = centered[i + lag];
            num += a * b;
            e0 += a * a;
            e1 += b * b;
        }
        let denom = (e0 * e1).sqrt();
        if denom > 1e-18 { num / denom } else { -1.0 }
    };

    let mut best_lag = min_lag;
    let mut best_val = f64::NEG_INFINITY;
    for lag in min_lag..=max_lag {
        let v = corr(lag);
        if v > best_val {
            best_val = v;
            best_lag = lag;
        }
    }
    if !best_val.is_finite() || best_val <= 0.0 {
        return None;
    }

    let refined = if best_lag > min_lag && best_lag < max_lag {
        let ym = corr(best_lag - 1);
        let y0 = best_val;
        let yp = corr(best_lag + 1);
        let denom = ym - 2.0 * y0 + yp;
        let delta = if denom.abs() > 1e-18 {
            (0.5 * (ym - yp) / denom).clamp(-0.5, 0.5)
        } else {
            0.0
        };
        best_lag as f64 + delta
    } else {
        best_lag as f64
    };

    if refined > 0.0 {
        Some(sample_rate / refined)
    } else {
        None
    }
}

// ---------------------------------------------------------------------------
// JSFX runner via gedk-ysfx-host
// ---------------------------------------------------------------------------

fn run_jsfx_dsp(
    compiled: &Compiled,
    num_outputs: usize,
    case: &BehavioralCase,
    param_map: &HashMap<String, (usize, u32)>,
    rate_inputs: &[(f64, Vec<Vec<f64>>, usize)],
) -> Result<Vec<RateResult>, String> {
    let dir = tempfile::tempdir().map_err(|e| format!("tempdir failed: {e}"))?;
    let jsfx_path = dir.path().join("effect.jsfx");
    fs::write(&jsfx_path, &compiled.jsfx).map_err(|e| format!("write jsfx failed: {e}"))?;
    for asset in &compiled.staged_assets {
        let p = dir.path().join(&asset.relative_path);
        if let Some(parent) = p.parent() {
            fs::create_dir_all(parent).map_err(|e| format!("mkdir asset failed: {e}"))?;
        }
        fs::write(&p, &asset.bytes).map_err(|e| format!("write asset failed: {e}"))?;
    }

    let mut results = Vec::with_capacity(rate_inputs.len());
    for (sr, inputs, total_frames) in rate_inputs {
        // Fresh Effect instance per sample rate so all state, MIDI queues, and sliders reset cleanly.
        let mut fx = gedk_ysfx_host::Effect::load_file(&jsfx_path, Some(dir.path()), None)
            .map_err(|e| format!("ysfx load failed: {e}"))?;
        fx.set_sample_rate(*sr);
        fx.set_block_size(64);
        fx.init();

        for (k, v) in &case.params {
            let (_, slider_num) = param_map[k.as_str()];
            fx.set_slider(slider_num, v.0);
        }

        let segments = build_segments(*total_frames, &case.param_script);
        let mut outputs = vec![vec![0.0_f64; *total_frames]; num_outputs];
        let mut midi_out = Vec::new();
        let mut blk_in: Vec<Vec<f64>> = (0..inputs.len()).map(|_| Vec::with_capacity(64)).collect();

        for (seg_start, seg_end, updates) in segments {
            for (pname, val) in updates {
                let (_, slider_num) = param_map[pname.as_str()];
                fx.set_slider(slider_num, val);
            }
            let mut pos = seg_start;
            while pos < seg_end {
                let block = (seg_end - pos).min(64);
                for ev in &case.midi_in {
                    let off = ev.offset as usize;
                    if off >= pos && off < pos + block {
                        fx.send_midi((off - pos) as u32, &ev.bytes);
                    }
                }
                let blk_out = if inputs.is_empty() {
                    fx.process_silence(0, num_outputs, block)
                } else {
                    for (dst, src) in blk_in.iter_mut().zip(inputs.iter()) {
                        dst.clear();
                        dst.extend_from_slice(&src[pos..pos + block]);
                    }
                    fx.process(&blk_in, num_outputs)
                };
                for ch in 0..num_outputs {
                    outputs[ch][pos..pos + block].copy_from_slice(&blk_out[ch][..block]);
                }
                for m in fx.receive_midi() {
                    midi_out.push(MidiEventSpec {
                        offset: pos as u32 + m.offset,
                        bytes: m.bytes,
                    });
                }
                pos += block;
            }
        }

        let vars: HashMap<String, f64> = fx.variables().into_iter().collect();
        let pdc_delay = vars.get("pdc_delay").copied().unwrap_or(0.0);
        let ext_tail_size = vars.get("ext_tail_size").copied().unwrap_or(0.0);
        let gain_reduction_db = vars.get("ext_gr_meter").copied().unwrap_or(0.0);

        results.push(RateResult {
            outputs,
            midi_out,
            pdc_delay,
            ext_tail_size,
            gain_reduction_db,
        });
    }
    Ok(results)
}

fn build_segments(
    total_frames: usize,
    script: &[ParamScriptEntry],
) -> Vec<(usize, usize, Vec<(String, f64)>)> {
    if total_frames == 0 {
        return Vec::new();
    }
    let mut grouped: BTreeMap<usize, Vec<(String, f64)>> = BTreeMap::new();
    for e in script {
        grouped
            .entry(e.frame)
            .or_default()
            .push((e.param.clone(), e.value.0));
    }
    let mut cut_points: Vec<usize> = vec![0];
    for &f in grouped.keys() {
        if f > 0 && f < total_frames {
            cut_points.push(f);
        }
    }
    cut_points.push(total_frames);
    let mut segs = Vec::new();
    for w in cut_points.windows(2) {
        let start = w[0];
        let end = w[1];
        let updates = grouped.remove(&start).unwrap_or_default();
        segs.push((start, end, updates));
    }
    segs
}

// ---------------------------------------------------------------------------
// Standalone pure-Rust DSP runner via `rustc`
// ---------------------------------------------------------------------------

fn encode_case_request(
    req: &mut Vec<u8>,
    case: &BehavioralCase,
    param_map: &HashMap<String, (usize, u32)>,
    rate_inputs: &[(f64, Vec<Vec<f64>>, usize)],
) {
    req.extend_from_slice(&(rate_inputs.len() as u32).to_le_bytes());
    for (sr, inputs, total_frames) in rate_inputs {
        req.extend_from_slice(&sr.to_le_bytes());
        req.extend_from_slice(&(inputs.len() as u32).to_le_bytes());
        req.extend_from_slice(&(*total_frames as u32).to_le_bytes());
        for ch in inputs {
            for &s in ch {
                req.extend_from_slice(&s.to_le_bytes());
            }
        }
        // Initial params
        req.extend_from_slice(&(case.params.len() as u32).to_le_bytes());
        for (k, v) in &case.params {
            let (pidx, _) = param_map[k.as_str()];
            req.extend_from_slice(&(pidx as u32).to_le_bytes());
            req.extend_from_slice(&v.0.to_le_bytes());
        }
        // Param script
        req.extend_from_slice(&(case.param_script.len() as u32).to_le_bytes());
        for e in &case.param_script {
            let (pidx, _) = param_map[e.param.as_str()];
            req.extend_from_slice(&(e.frame as u32).to_le_bytes());
            req.extend_from_slice(&(pidx as u32).to_le_bytes());
            req.extend_from_slice(&e.value.0.to_le_bytes());
        }
        // MIDI in
        req.extend_from_slice(&(case.midi_in.len() as u32).to_le_bytes());
        for ev in &case.midi_in {
            req.extend_from_slice(&ev.offset.to_le_bytes());
            req.extend_from_slice(&(ev.bytes.len() as u32).to_le_bytes());
            req.extend_from_slice(&ev.bytes);
        }
    }
}

fn total_case_frames(p: &PreparedBehavioral<'_>) -> usize {
    p.rate_inputs.iter().map(|(_, _, frames)| *frames).sum()
}

fn build_rust_batches(
    prepared: &[PreparedBehavioral<'_>],
    num_workers: usize,
) -> Vec<(u8, Vec<usize>)> {
    if prepared.is_empty() {
        return Vec::new();
    }
    // Split high-frame-count multi-rate cases into small opt-level=1 batches so
    // heavy DSP loops (e.g. multi-SR reverbs/filters) execute in milliseconds,
    // while short cases compile in LPT-balanced opt-level=0 batches.
    let mut heavy_opt1: Vec<usize> = Vec::new();
    let mut light_opt0: Vec<usize> = Vec::new();
    for (i, p) in prepared.iter().enumerate() {
        if total_case_frames(p) >= 24_000 {
            heavy_opt1.push(i);
        } else {
            light_opt0.push(i);
        }
    }

    let mut jobs: Vec<(u8, Vec<usize>)> = Vec::new();
    if !heavy_opt1.is_empty() {
        heavy_opt1.sort_by(|&a, &b| total_case_frames(&prepared[b]).cmp(&total_case_frames(&prepared[a])));
        for chunk in heavy_opt1.chunks(2) {
            jobs.push((1, chunk.to_vec()));
        }
    }
    if !light_opt0.is_empty() {
        let opt0_batches = num_workers.clamp(1, 12).min(light_opt0.len());
        light_opt0.sort_by(|&a, &b| total_case_frames(&prepared[b]).cmp(&total_case_frames(&prepared[a])));
        let mut buckets: Vec<Vec<usize>> = (0..opt0_batches).map(|_| Vec::new()).collect();
        let mut bucket_cost = vec![0usize; opt0_batches];
        for idx in light_opt0 {
            let target = bucket_cost
                .iter()
                .enumerate()
                .min_by_key(|&(_, &c)| c)
                .map(|(b, _)| b)
                .unwrap_or(0);
            bucket_cost[target] += 4_096 + total_case_frames(&prepared[idx]);
            buckets[target].push(idx);
        }
        for b in buckets {
            if !b.is_empty() {
                jobs.push((0, b));
            }
        }
    }
    jobs
}

fn run_rust_dsp_crate_chunk(
    prepared: &[&PreparedBehavioral<'_>],
    opt_level: u8,
) -> Result<Vec<Result<Vec<RateResult>, String>>, String> {
    let dir = tempfile::tempdir().map_err(|e| format!("tempdir failed: {e}"))?;
    let main_rs = dir.path().join("main.rs");
    let bin_path = dir.path().join("runner_batch");

    let mut main_src = String::with_capacity(4096 + prepared.len() * 128);
    for (i, p) in prepared.iter().enumerate() {
        let mod_path = dir.path().join(format!("case_{i}.rs"));
        fs::write(&mod_path, &p.rust_compiled.rust)
            .map_err(|e| format!("write case_{i}.rs failed: {e}"))?;
        let _ = writeln!(main_src, "mod case_{i};");
    }
    main_src.push_str(RUST_BATCH_HARNESS_PREFIX);
    for i in 0..prepared.len() {
        let _ = writeln!(main_src, "impl_runner_dsp!(case_{i}::Dsp);");
    }
    main_src.push_str(RUST_BATCH_HARNESS_MAIN_HEAD);
    for i in 0..prepared.len() {
        let _ = writeln!(
            main_src,
            "        {i} => run_one::<case_{i}::Dsp>(&buf, &mut pos, &mut out_bytes),"
        );
    }
    main_src.push_str(RUST_BATCH_HARNESS_SUFFIX);
    fs::write(&main_rs, &main_src).map_err(|e| format!("write main.rs failed: {e}"))?;

    let status = Command::new("rustc")
        .arg("--edition=2024")
        .arg("-C")
        .arg(format!("opt-level={opt_level}"))
        .arg("-C")
        .arg("codegen-units=2")
        .arg(&main_rs)
        .arg("-o")
        .arg(&bin_path)
        .output()
        .map_err(|e| format!("failed to spawn rustc: {e}"))?;
    if !status.status.success() {
        return Err(format!(
            "batched rustc failed:\n{}",
            String::from_utf8_lossy(&status.stderr)
        ));
    }

    let mut req = Vec::new();
    req.extend_from_slice(&(prepared.len() as u32).to_le_bytes());
    for (i, p) in prepared.iter().enumerate() {
        req.extend_from_slice(&(i as u32).to_le_bytes());
        encode_case_request(&mut req, p.case, &p.param_idx_by_id, &p.rate_inputs);
    }

    let mut child = Command::new(&bin_path)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| format!("failed to spawn batched Rust DSP runner: {e}"))?;
    {
        let mut stdin = child.stdin.take().unwrap();
        stdin
            .write_all(&req)
            .map_err(|e| format!("failed writing stdin to batched Rust DSP runner: {e}"))?;
    }
    let out = child
        .wait_with_output()
        .map_err(|e| format!("failed waiting for batched Rust DSP runner: {e}"))?;
    if !out.status.success() {
        return Err(format!(
            "batched Rust DSP runner exited with {:?}:\n{}",
            out.status.code(),
            String::from_utf8_lossy(&out.stderr)
        ));
    }

    let mut pos = 0usize;
    let mut results = Vec::with_capacity(prepared.len());
    for p in prepared {
        let rr = decode_rust_response_at(&out.stdout, &mut pos, p.rate_inputs.len())?;
        results.push(Ok(rr));
    }
    Ok(results)
}

fn run_rust_dsp(
    compiled: &CompiledNativeDsp,
    case: &BehavioralCase,
    param_map: &HashMap<String, (usize, u32)>,
    rate_inputs: &[(f64, Vec<Vec<f64>>, usize)],
) -> Result<Vec<RateResult>, String> {
    let dir = tempfile::tempdir().map_err(|e| format!("tempdir failed: {e}"))?;
    let dsp_rs = dir.path().join("dsp.rs");
    let main_rs = dir.path().join("main.rs");
    let bin_path = dir.path().join("runner");

    fs::write(&dsp_rs, &compiled.rust).map_err(|e| format!("write dsp.rs failed: {e}"))?;
    fs::write(&main_rs, RUST_HARNESS_MAIN_SRC).map_err(|e| format!("write main.rs failed: {e}"))?;

    let status = Command::new("rustc")
        .arg("--edition=2024")
        .arg("-C")
        .arg("opt-level=1")
        .arg(&main_rs)
        .arg("-o")
        .arg(&bin_path)
        .output()
        .map_err(|e| format!("failed to spawn rustc: {e}"))?;
    if !status.status.success() {
        return Err(format!(
            "rustc failed to compile generated Rust DSP:\n{}",
            String::from_utf8_lossy(&status.stderr)
        ));
    }

    // Encode binary request for all sample rates.
    let mut req = Vec::new();
    encode_case_request(&mut req, case, param_map, rate_inputs);

    let mut child = Command::new(&bin_path)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| format!("failed to spawn compiled Rust DSP runner: {e}"))?;
    {
        let mut stdin = child.stdin.take().unwrap();
        stdin
            .write_all(&req)
            .map_err(|e| format!("failed writing stdin to Rust DSP runner: {e}"))?;
    }
    let out = child
        .wait_with_output()
        .map_err(|e| format!("failed waiting for Rust DSP runner: {e}"))?;
    if !out.status.success() {
        return Err(format!(
            "compiled Rust DSP runner exited with {:?}:\n{}",
            out.status.code(),
            String::from_utf8_lossy(&out.stderr)
        ));
    }

    decode_rust_response(&out.stdout, rate_inputs.len())
}

fn decode_rust_response(buf: &[u8], expected_rates: usize) -> Result<Vec<RateResult>, String> {
    let mut pos = 0usize;
    decode_rust_response_at(buf, &mut pos, expected_rates)
}

fn decode_rust_response_at(
    buf: &[u8],
    pos: &mut usize,
    expected_rates: usize,
) -> Result<Vec<RateResult>, String> {
    let read_u32 = |p: &mut usize| -> Result<u32, String> {
        if *p + 4 > buf.len() {
            return Err("truncated Rust DSP runner output (u32)".to_string());
        }
        let v = u32::from_le_bytes(buf[*p..*p + 4].try_into().unwrap());
        *p += 4;
        Ok(v)
    };
    let read_f64 = |p: &mut usize| -> Result<f64, String> {
        if *p + 8 > buf.len() {
            return Err("truncated Rust DSP runner output (f64)".to_string());
        }
        let v = f64::from_le_bytes(buf[*p..*p + 8].try_into().unwrap());
        *p += 8;
        Ok(v)
    };

    let mut results = Vec::with_capacity(expected_rates);
    for _ in 0..expected_rates {
        let num_out = read_u32(pos)? as usize;
        let frames = read_u32(pos)? as usize;
        let mut outputs = Vec::with_capacity(num_out);
        for _ in 0..num_out {
            let mut ch = Vec::with_capacity(frames);
            for _ in 0..frames {
                ch.push(read_f64(pos)?);
            }
            outputs.push(ch);
        }
        let pdc_delay = read_f64(pos)?;
        let ext_tail_size = read_f64(pos)?;
        let gain_reduction_db = read_f64(pos)?;
        let midi_count = read_u32(pos)? as usize;
        let mut midi_out = Vec::with_capacity(midi_count);
        for _ in 0..midi_count {
            let offset = read_u32(pos)?;
            let len = read_u32(pos)? as usize;
            if *pos + len > buf.len() {
                return Err("truncated Rust DSP runner output (midi bytes)".to_string());
            }
            let bytes = buf[*pos..*pos + len].to_vec();
            *pos += len;
            midi_out.push(MidiEventSpec { offset, bytes });
        }
        results.push(RateResult {
            outputs,
            midi_out,
            pdc_delay,
            ext_tail_size,
            gain_reduction_db,
        });
    }
    Ok(results)
}

const RUST_BATCH_HARNESS_PREFIX: &str = r#"
use std::collections::BTreeMap;
use std::io::{self, Read, Write};

#[inline]
fn read_u32(buf: &[u8], p: &mut usize) -> u32 {
    let v = u32::from_le_bytes(buf[*p..*p + 4].try_into().unwrap());
    *p += 4;
    v
}

#[inline]
fn read_f64(buf: &[u8], p: &mut usize) -> f64 {
    let v = f64::from_le_bytes(buf[*p..*p + 8].try_into().unwrap());
    *p += 8;
    v
}

trait RunnerDsp {
    const NUM_OUT: usize;
    fn new_dsp() -> Self;
    fn init_dsp(&mut self, sr: f64);
    fn set_param_dsp(&mut self, idx: usize, val: f64);
    fn apply_sliders_dsp(&mut self);
    fn set_host_block_size_dsp(&mut self, block: usize);
    fn push_midi_short_dsp(&mut self, rel: u32, st: u8, d1: u8, d2: u8);
    fn push_midi_sysex_dsp(&mut self, rel: u32, bytes: &[u8]);
    fn process_block_dsp(&mut self, inputs: &[&[f64]], outputs: &mut [&mut [f64]], block: usize);
    fn drain_midi_out_dsp(&mut self, cb: &mut dyn FnMut(u32, &[u8]));
    fn pdc_delay_dsp(&self) -> f64;
    fn ext_tail_size_dsp(&self) -> f64;
    fn gain_reduction_db_dsp(&self) -> f64;
}

macro_rules! impl_runner_dsp {
    ($ty:path) => {
        impl RunnerDsp for $ty {
            const NUM_OUT: usize = <$ty>::NUM_OUTPUTS;
            fn new_dsp() -> Self { <$ty>::new() }
            fn init_dsp(&mut self, sr: f64) { self.init(sr); }
            fn set_param_dsp(&mut self, idx: usize, val: f64) { self.set_param(idx, val); }
            fn apply_sliders_dsp(&mut self) { self.apply_sliders(); }
            fn set_host_block_size_dsp(&mut self, block: usize) { self.set_host_block_size(block); }
            fn push_midi_short_dsp(&mut self, rel: u32, st: u8, d1: u8, d2: u8) {
                self.push_midi_short(rel, st, d1, d2);
            }
            fn push_midi_sysex_dsp(&mut self, rel: u32, bytes: &[u8]) {
                self.push_midi_sysex(rel, bytes);
            }
            fn process_block_dsp(&mut self, inputs: &[&[f64]], outputs: &mut [&mut [f64]], block: usize) {
                self.process_block(inputs, outputs, block);
            }
            fn drain_midi_out_dsp(&mut self, cb: &mut dyn FnMut(u32, &[u8])) {
                self.drain_midi_out(cb);
            }
            fn pdc_delay_dsp(&self) -> f64 { self.pdc_delay() }
            fn ext_tail_size_dsp(&self) -> f64 { self.ext_tail_size() }
            fn gain_reduction_db_dsp(&self) -> f64 { self.gain_reduction_db() }
        }
    };
}

fn run_one<D: RunnerDsp>(buf: &[u8], pos: &mut usize, out_bytes: &mut Vec<u8>) {
    let num_rates = read_u32(buf, pos) as usize;
    for _ in 0..num_rates {
        let sr = read_f64(buf, pos);
        let num_in = read_u32(buf, pos) as usize;
        let total_frames = read_u32(buf, pos) as usize;
        let mut inputs = Vec::with_capacity(num_in);
        for _ in 0..num_in {
            let mut ch = Vec::with_capacity(total_frames);
            for _ in 0..total_frames {
                ch.push(read_f64(buf, pos));
            }
            inputs.push(ch);
        }
        let num_init_params = read_u32(buf, pos) as usize;
        let mut init_params = Vec::with_capacity(num_init_params);
        for _ in 0..num_init_params {
            let idx = read_u32(buf, pos) as usize;
            let val = read_f64(buf, pos);
            init_params.push((idx, val));
        }
        let num_script = read_u32(buf, pos) as usize;
        let mut grouped: BTreeMap<usize, Vec<(usize, f64)>> = BTreeMap::new();
        for _ in 0..num_script {
            let frame = read_u32(buf, pos) as usize;
            let idx = read_u32(buf, pos) as usize;
            let val = read_f64(buf, pos);
            grouped.entry(frame).or_default().push((idx, val));
        }
        let num_midi = read_u32(buf, pos) as usize;
        let mut midi_in: Vec<(u32, Vec<u8>)> = Vec::with_capacity(num_midi);
        for _ in 0..num_midi {
            let off = read_u32(buf, pos);
            let len = read_u32(buf, pos) as usize;
            let bytes = buf[*pos..*pos + len].to_vec();
            *pos += len;
            midi_in.push((off, bytes));
        }

        let mut fx = D::new_dsp();
        fx.init_dsp(sr);
        for (idx, val) in init_params {
            fx.set_param_dsp(idx, val);
        }
        fx.apply_sliders_dsp();

        let num_out = D::NUM_OUT;
        let mut outputs = vec![vec![0.0_f64; total_frames]; num_out];
        let mut midi_out: Vec<(u32, Vec<u8>)> = Vec::new();
        let mut blk_out: Vec<Vec<f64>> = vec![vec![0.0_f64; 64]; num_out];

        let mut cut_points = vec![0usize];
        for &f in grouped.keys() {
            if f > 0 && f < total_frames {
                cut_points.push(f);
            }
        }
        if total_frames > 0 {
            cut_points.push(total_frames);
        }

        for w in cut_points.windows(2) {
            let seg_start = w[0];
            let seg_end = w[1];
            if let Some(updates) = grouped.remove(&seg_start) {
                for (idx, val) in updates {
                    fx.set_param_dsp(idx, val);
                }
                fx.apply_sliders_dsp();
            }
            let mut cur = seg_start;
            while cur < seg_end {
                let block = (seg_end - cur).min(64);
                fx.set_host_block_size_dsp(block);
                for (off, bytes) in &midi_in {
                    let o = *off as usize;
                    if o >= cur && o < cur + block {
                        let rel = (o - cur) as u32;
                        if bytes.len() <= 3 && !bytes.is_empty() && bytes[0] != 0xF0 {
                            let st = bytes[0];
                            let d1 = bytes.get(1).copied().unwrap_or(0);
                            let d2 = bytes.get(2).copied().unwrap_or(0);
                            fx.push_midi_short_dsp(rel, st, d1, d2);
                        } else {
                            fx.push_midi_sysex_dsp(rel, bytes);
                        }
                    }
                }
                let in_slices: Vec<&[f64]> =
                    inputs.iter().map(|ch| &ch[cur..cur + block]).collect();
                for v in &mut blk_out {
                    v[..block].fill(0.0);
                }
                {
                    let mut out_slices: Vec<&mut [f64]> =
                        blk_out.iter_mut().map(|v| &mut v[..block]).collect();
                    fx.process_block_dsp(&in_slices, &mut out_slices, block);
                }
                for ch in 0..num_out {
                    outputs[ch][cur..cur + block].copy_from_slice(&blk_out[ch][..block]);
                }
                fx.drain_midi_out_dsp(&mut |rel_off, bytes| {
                    midi_out.push((cur as u32 + rel_off, bytes.to_vec()));
                });
                cur += block;
            }
        }

        out_bytes.extend_from_slice(&(num_out as u32).to_le_bytes());
        out_bytes.extend_from_slice(&(total_frames as u32).to_le_bytes());
        for ch in &outputs {
            for &s in ch {
                out_bytes.extend_from_slice(&s.to_le_bytes());
            }
        }
        out_bytes.extend_from_slice(&fx.pdc_delay_dsp().to_le_bytes());
        out_bytes.extend_from_slice(&fx.ext_tail_size_dsp().to_le_bytes());
        out_bytes.extend_from_slice(&fx.gain_reduction_db_dsp().to_le_bytes());
        out_bytes.extend_from_slice(&(midi_out.len() as u32).to_le_bytes());
        for (off, bytes) in midi_out {
            out_bytes.extend_from_slice(&off.to_le_bytes());
            out_bytes.extend_from_slice(&(bytes.len() as u32).to_le_bytes());
            out_bytes.extend_from_slice(&bytes);
        }
    }
}
"#;

const RUST_BATCH_HARNESS_MAIN_HEAD: &str = r#"
fn main() {
    let mut buf = Vec::new();
    io::stdin().read_to_end(&mut buf).expect("read stdin");
    let mut pos = 0usize;
    let num_cases = read_u32(&buf, &mut pos) as usize;
    let mut out_bytes = Vec::new();
    for _ in 0..num_cases {
        let case_idx = read_u32(&buf, &mut pos) as usize;
        match case_idx {
"#;

const RUST_BATCH_HARNESS_SUFFIX: &str = r#"
            other => panic!("unknown case index {other}"),
        }
    }
    io::stdout().write_all(&out_bytes).expect("write stdout");
}
"#;

const RUST_HARNESS_MAIN_SRC: &str = r#"
mod dsp;

use std::collections::BTreeMap;
use std::io::{self, Read, Write};

fn main() {
    let mut buf = Vec::new();
    io::stdin().read_to_end(&mut buf).expect("read stdin");
    let mut pos = 0usize;
    let read_u32 = |p: &mut usize| -> u32 {
        let v = u32::from_le_bytes(buf[*p..*p + 4].try_into().unwrap());
        *p += 4;
        v
    };
    let read_f64 = |p: &mut usize| -> f64 {
        let v = f64::from_le_bytes(buf[*p..*p + 8].try_into().unwrap());
        *p += 8;
        v
    };

    let num_rates = read_u32(&mut pos) as usize;
    let mut out_bytes = Vec::new();

    for _ in 0..num_rates {
        let sr = read_f64(&mut pos);
        let num_in = read_u32(&mut pos) as usize;
        let total_frames = read_u32(&mut pos) as usize;
        let mut inputs = Vec::with_capacity(num_in);
        for _ in 0..num_in {
            let mut ch = Vec::with_capacity(total_frames);
            for _ in 0..total_frames {
                ch.push(read_f64(&mut pos));
            }
            inputs.push(ch);
        }
        let num_init_params = read_u32(&mut pos) as usize;
        let mut init_params = Vec::with_capacity(num_init_params);
        for _ in 0..num_init_params {
            let idx = read_u32(&mut pos) as usize;
            let val = read_f64(&mut pos);
            init_params.push((idx, val));
        }
        let num_script = read_u32(&mut pos) as usize;
        let mut grouped: BTreeMap<usize, Vec<(usize, f64)>> = BTreeMap::new();
        for _ in 0..num_script {
            let frame = read_u32(&mut pos) as usize;
            let idx = read_u32(&mut pos) as usize;
            let val = read_f64(&mut pos);
            grouped.entry(frame).or_default().push((idx, val));
        }
        let num_midi = read_u32(&mut pos) as usize;
        let mut midi_in: Vec<(u32, Vec<u8>)> = Vec::with_capacity(num_midi);
        for _ in 0..num_midi {
            let off = read_u32(&mut pos);
            let len = read_u32(&mut pos) as usize;
            let bytes = buf[pos..pos + len].to_vec();
            pos += len;
            midi_in.push((off, bytes));
        }

        let mut fx = dsp::Dsp::new();
        fx.init(sr);
        for (idx, val) in init_params {
            fx.set_param(idx, val);
        }
        fx.apply_sliders();

        let num_out = dsp::Dsp::NUM_OUTPUTS;
        let mut outputs = vec![vec![0.0_f64; total_frames]; num_out];
        let mut midi_out: Vec<(u32, Vec<u8>)> = Vec::new();

        let mut cut_points = vec![0usize];
        for &f in grouped.keys() {
            if f > 0 && f < total_frames {
                cut_points.push(f);
            }
        }
        if total_frames > 0 {
            cut_points.push(total_frames);
        }

        for w in cut_points.windows(2) {
            let seg_start = w[0];
            let seg_end = w[1];
            if let Some(updates) = grouped.remove(&seg_start) {
                for (idx, val) in updates {
                    fx.set_param(idx, val);
                }
                fx.apply_sliders();
            }
            let mut cur = seg_start;
            while cur < seg_end {
                let block = (seg_end - cur).min(64);
                fx.set_host_block_size(block);
                for (off, bytes) in &midi_in {
                    let o = *off as usize;
                    if o >= cur && o < cur + block {
                        let rel = (o - cur) as u32;
                        if bytes.len() <= 3 && !bytes.is_empty() && bytes[0] != 0xF0 {
                            let st = bytes[0];
                            let d1 = bytes.get(1).copied().unwrap_or(0);
                            let d2 = bytes.get(2).copied().unwrap_or(0);
                            fx.push_midi_short(rel, st, d1, d2);
                        } else {
                            fx.push_midi_sysex(rel, bytes);
                        }
                    }
                }
                let in_slices: Vec<&[f64]> = inputs.iter().map(|ch| &ch[cur..cur + block]).collect();
                let mut blk_out: Vec<Vec<f64>> = vec![vec![0.0_f64; block]; num_out];
                {
                    let mut out_slices: Vec<&mut [f64]> = blk_out.iter_mut().map(|v| v.as_mut_slice()).collect();
                    fx.process_block(&in_slices, &mut out_slices, block);
                }
                for ch in 0..num_out {
                    outputs[ch][cur..cur + block].copy_from_slice(&blk_out[ch]);
                }
                fx.drain_midi_out(|rel_off, bytes| {
                    midi_out.push((cur as u32 + rel_off, bytes.to_vec()));
                });
                cur += block;
            }
        }

        out_bytes.extend_from_slice(&(num_out as u32).to_le_bytes());
        out_bytes.extend_from_slice(&(total_frames as u32).to_le_bytes());
        for ch in &outputs {
            for &s in ch {
                out_bytes.extend_from_slice(&s.to_le_bytes());
            }
        }
        out_bytes.extend_from_slice(&fx.pdc_delay().to_le_bytes());
        out_bytes.extend_from_slice(&fx.ext_tail_size().to_le_bytes());
        out_bytes.extend_from_slice(&fx.gain_reduction_db().to_le_bytes());
        out_bytes.extend_from_slice(&(midi_out.len() as u32).to_le_bytes());
        for (off, bytes) in midi_out {
            out_bytes.extend_from_slice(&off.to_le_bytes());
            out_bytes.extend_from_slice(&(bytes.len() as u32).to_le_bytes());
            out_bytes.extend_from_slice(&bytes);
        }
    }

    io::stdout().write_all(&out_bytes).expect("write stdout");
}
"#;
