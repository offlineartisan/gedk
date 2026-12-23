use std::fs;
use std::path::PathBuf;
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};

use gedk_fx_compiler::functional::emit_rust::{
    emit_faithful_trig_prelude, emit_lookahead_bq_prelude, gedk_cos_faithful_f32,
    gedk_cos_faithful_f64, gedk_sin_faithful_f32, gedk_sin_faithful_f64,
};
use gedk_fx_compiler::functional::interval_fixpoint::analyze_fixpoint;
use gedk_fx_compiler::functional::{FunctionalOptMode, LoopStage, opt};
use gedk_fx_compiler::{
    CompiledDsp, GraphInterpreter, NativeDspOptions, Severity, check_program_from_source,
    compile_native_rust_dsp_from_source,
};

static TMP_COUNTER: AtomicU64 = AtomicU64::new(0);

fn fresh_temp_dir(label: &str) -> PathBuf {
    let id = TMP_COUNTER.fetch_add(1, Ordering::Relaxed);
    let pid = std::process::id();
    let dir = std::env::temp_dir().join(format!("gedk_opt_passes_{label}_{pid}_{id}"));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).expect("create temp test dir");
    dir
}

fn compile_and_run_rustc(label: &str, files: &[(&str, &str)], main_src: &str) -> String {
    let dir = fresh_temp_dir(label);
    for (name, content) in files {
        fs::write(dir.join(name), content).expect("write generated dsp file");
    }
    let main_path = dir.join("main.rs");
    let bin_path = dir.join("runner");
    fs::write(&main_path, main_src).expect("write runner main.rs");

    let output = Command::new("rustc")
        .arg("-C")
        .arg("opt-level=3")
        .arg("-A")
        .arg("warnings")
        .arg(&main_path)
        .arg("-o")
        .arg(&bin_path)
        .output()
        .expect("invoke rustc");
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        let _ = fs::remove_dir_all(&dir);
        panic!("rustc failed for {label}:\n{stderr}");
    }

    let run = Command::new(&bin_path)
        .output()
        .expect("run compiled test binary");
    let stdout = String::from_utf8_lossy(&run.stdout).into_owned();
    let stderr = String::from_utf8_lossy(&run.stderr).into_owned();
    let _ = fs::remove_dir_all(&dir);
    assert!(
        run.status.success(),
        "test runner {label} failed:\nstdout:\n{stdout}\nstderr:\n{stderr}"
    );
    stdout
}

fn opts_with_mode(mode: FunctionalOptMode) -> NativeDspOptions {
    NativeDspOptions {
        functional_mode: mode,
        ..NativeDspOptions::default()
    }
}

fn count_non_def_occurrences(src: &str, needle: &str, def_prefix: &str) -> usize {
    src.lines()
        .filter(|line| !line.trim_start().starts_with(def_prefix))
        .map(|line| line.matches(needle).count())
        .sum()
}

const SRC_02_ONE_POLE_SMOOTH: &str = r#"
import { bus, createPlugin, feedback, host, useDsp, useParam } from "gedk/std";

function OnePoleSmooth() {
  const cutoff = useParam({
    id: "cutoff",
    name: "Cutoff (Hz)",
    default: 1800,
    min: 20,
    max: 20000,
    scale: "log",
  });
  const drive = useParam({
    id: "drive",
    name: "Input Gain",
    default: 1.0,
    min: 0.1,
    max: 2.0,
    step: 0.01,
  });

  useDsp(
    (input: SignalBus<2>, p: { cutoff: Signal; drive: Signal }): SignalBus<2> => {
      const coef = Math.exp((-2 * Math.PI * p.cutoff) / host.sampleRate);
      const xL = input[0] * p.drive;
      const xR = input[1] * p.drive;
      const yL = feedback((prev: Signal): Signal => xL + coef * (prev - xL));
      const yR = feedback((prev: Signal): Signal => xR + coef * (prev - xR));
      return bus(yL, yR);
    },
    { cutoff, drive },
  );
  return null;
}

export default createPlugin(OnePoleSmooth, {
  name: "One-Pole Smooth",
  inputs: ["L", "R"],
  outputs: ["L", "R"],
});
"#;

const SRC_03_LFO_FEEDBACK_DELAY: &str = r#"
import { bus, createPlugin, delay, feedback, host, select, useDsp, useParam } from "gedk/std";

function LfoFeedbackDelay() {
  const lfoRate = useParam({
    id: "lfoRate",
    name: "LFO Rate (Hz)",
    default: 2.5,
    min: 0.1,
    max: 12.0,
    step: 0.05,
  });
  const fb = useParam({
    id: "fb",
    name: "Feedback",
    default: 0.45,
    min: 0,
    max: 0.85,
    step: 0.01,
  });
  const mix = useParam({
    id: "mix",
    name: "Wet/Dry Mix",
    default: 0.5,
    min: 0,
    max: 1,
    step: 0.01,
  });

  useDsp(
    (
      input: SignalBus<2>,
      p: { lfoRate: Signal; fb: Signal; mix: Signal },
    ): SignalBus<2> => {
      const inc = Math.min(Math.max(p.lfoRate / host.sampleRate, 0), 0.25);
      const phase = feedback((prev: Signal): Signal => {
        const advanced = prev + inc;
        return select(advanced >= 1, advanced - 1, advanced);
      });
      const lfo = 0.5 + 0.5 * Math.sin(2 * Math.PI * phase);
      const tapL = 64 + 64 * lfo;
      const tapR = 80 + 48 * lfo;
      const preR = delay(delay(input[1], 3) * 0.7071067811865476, 2);
      const wetL = feedback((prev: Signal): Signal => delay(input[0] + prev * p.fb, tapL, 255));
      const wetR = feedback((prev: Signal): Signal => delay(preR + prev * p.fb, tapR, 255));
      const dry = 1 - p.mix;
      return bus(input[0] * dry + wetL * p.mix, input[1] * dry + wetR * p.mix);
    },
    { lfoRate, fb, mix },
  );
  return null;
}

export default createPlugin(LfoFeedbackDelay, {
  name: "LFO Feedback Delay",
  inputs: ["L", "R"],
  outputs: ["L", "R"],
});
"#;

const SRC_04_QUAD_RESONANT_SVF: &str = r#"
import { bus, createPlugin, feedback, host, useDsp, useParam } from "gedk/std";

function svfVoice(x: Signal, g: Signal, k: Signal): Signal {
  const a1 = 1 / (1 + g * (g + k));
  const a2 = g * a1;
  const a3 = g * a2;
  const state = feedback((ic: SignalBus<2>): SignalBus<2> => {
    const ic1 = ic[0];
    const ic2 = ic[1];
    const v3 = x - ic2;
    const v1 = a1 * ic1 + a2 * v3;
    const v2 = ic2 + a2 * ic1 + a3 * v3;
    const nextIc1 = 2 * v1 - ic1;
    const nextIc2 = 2 * v2 - ic2;
    return bus(nextIc1, nextIc2);
  });
  const v3o = x - state[1];
  return state[1] + a2 * state[0] + a3 * v3o;
}

function QuadResonantSvf() {
  const cutoff = useParam({
    id: "cutoff",
    name: "Base Cutoff (Hz)",
    default: 900,
    min: 60,
    max: 12000,
    scale: "log",
  });
  const res = useParam({
    id: "res",
    name: "Resonance (k)",
    default: 0.35,
    min: 0.08,
    max: 2.0,
    step: 0.01,
  });

  useDsp(
    (input: SignalBus<4>, p: { cutoff: Signal; res: Signal }): SignalBus<4> => {
      const w0 = Math.PI / host.sampleRate;
      const g0 = Math.tan(Math.min(Math.max(p.cutoff * 0.75 * w0, 0.001), 1.2));
      const g1 = Math.tan(Math.min(Math.max(p.cutoff * 1.0 * w0, 0.001), 1.2));
      const g2 = Math.tan(Math.min(Math.max(p.cutoff * 1.333 * w0, 0.001), 1.2));
      const g3 = Math.tan(Math.min(Math.max(p.cutoff * 1.75 * w0, 0.001), 1.2));

      const y0 = svfVoice(input[0], g0, p.res);
      const y1 = svfVoice(input[1], g1, p.res * 1.05);
      const y2 = svfVoice(input[2], g2, p.res * 1.1);
      const y3 = svfVoice(input[3], g3, p.res * 1.15);
      return bus(y0, y1, y2, y3);
    },
    { cutoff, res },
  );
  return null;
}

export default createPlugin(QuadResonantSvf, {
  name: "Quad Resonant SVF",
  inputs: ["V0", "V1", "V2", "V3"],
  outputs: ["V0", "V1", "V2", "V3"],
});
"#;

const SRC_05_SCHROEDER_FDN_REVERB: &str = r#"
import { bus, createPlugin, delay, feedback, useDsp, useParam } from "gedk/std";

function SchroederFdnReverb() {
  const decay = useParam({
    id: "decay",
    name: "Decay Gain",
    default: 0.484375,
    min: 0,
    max: 0.85,
    step: 0.01,
  });
  const damp = useParam({
    id: "damp",
    name: "HF Damping",
    default: 0.3,
    min: 0,
    max: 0.85,
    step: 0.01,
  });
  const mix = useParam({
    id: "mix",
    name: "Wet/Dry Mix",
    default: 0.4,
    min: 0,
    max: 1,
    step: 0.01,
  });

  useDsp(
    (input: SignalBus<2>, p: { decay: Signal; damp: Signal; mix: Signal }): SignalBus<2> => {
      const inL = input[0];
      const inR = input[1];
      const mono = 0.5 * (inL + inR);
      const keep = 1 - p.damp;

      const fdn = feedback((prev: SignalBus<8>): SignalBus<8> => {
        const y0 = prev[0];
        const y1 = prev[1];
        const y2 = prev[2];
        const y3 = prev[3];

        const t0 = y0 + y1;
        const t1 = y0 - y1;
        const t2 = y2 + y3;
        const t3 = y2 - y3;
        const m0 = 0.5 * (t0 + t2);
        const m1 = 0.5 * (t1 + t3);
        const m2 = 0.5 * (t0 - t2);
        const m3 = 0.5 * (t1 - t3);

        const lp0 = prev[4] * p.damp + m0 * keep;
        const lp1 = prev[5] * p.damp + m1 * keep;
        const lp2 = prev[6] * p.damp + m2 * keep;
        const lp3 = prev[7] * p.damp + m3 * keep;

        const d0 = delay(inL + p.decay * lp0, 149, 511);
        const d1 = delay(inR + p.decay * lp1, 211, 511);
        const d2 = delay(mono + p.decay * lp2, 263, 511);
        const d3 = delay(mono + p.decay * lp3, 317, 511);

        return bus(d0, d1, d2, d3, lp0, lp1, lp2, lp3);
      });

      const wetL = 0.5 * (fdn[0] + fdn[2]);
      const wetR = 0.5 * (fdn[1] + fdn[3]);
      const dry = 1 - p.mix;
      return bus(inL * dry + wetL * p.mix, inR * dry + wetR * p.mix);
    },
    { decay, damp, mix },
  );
  return null;
}

export default createPlugin(SchroederFdnReverb, {
  name: "Schroeder FDN Reverb",
  inputs: ["L", "R"],
  outputs: ["L", "R"],
});
"#;

const SRC_06_POLY8_SYNTH_CHAIN: &str = r#"
import { bus, createPlugin, feedback, host, select, useDsp, useParam } from "gedk/std";

function synthVoice(
  x: Signal,
  inc: Signal,
  coef: Signal,
  drive: Signal,
): Signal {
  const v = feedback((st: SignalBus<2>): SignalBus<2> => {
    const adv = st[0] + inc;
    const nextPhase = select(adv >= 1, adv - 1, adv);
    const osc = Math.sin(2 * Math.PI * st[0]);
    const mixIn = 0.5 * (x + osc);
    const nextLp = mixIn + coef * (st[1] - mixIn);
    return bus(nextPhase, nextLp);
  });
  const d = v[1] * drive;
  const d2 = d * d;
  return d - 0.3333333333333333 * (d2 * d);
}

function Poly8SynthChain() {
  const baseFreq = useParam({
    id: "baseFreq",
    name: "Base Freq (Hz)",
    default: 110,
    min: 40,
    max: 880,
    scale: "log",
  });
  const cutoff = useParam({
    id: "cutoff",
    name: "Filter Cutoff (Hz)",
    default: 1200,
    min: 80,
    max: 12000,
    scale: "log",
  });
  const drive = useParam({
    id: "drive",
    name: "Soft-Clip Drive",
    default: 0.85,
    min: 0.1,
    max: 1.5,
    step: 0.01,
  });

  useDsp(
    (
      input: SignalBus<2>,
      p: { baseFreq: Signal; cutoff: Signal; drive: Signal },
    ): SignalBus<2> => {
      const invSr = 1 / host.sampleRate;
      const coef = Math.exp(-2 * Math.PI * p.cutoff * invSr);
      const inL = input[0];
      const inR = input[1];

      const v0 = synthVoice(inL, Math.min(Math.max(p.baseFreq * 1.00 * invSr, 0), 0.25), coef, p.drive);
      const v1 = synthVoice(inR, Math.min(Math.max(p.baseFreq * 1.125 * invSr, 0), 0.25), coef, p.drive);
      const v2 = synthVoice(inL, Math.min(Math.max(p.baseFreq * 1.25 * invSr, 0), 0.25), coef, p.drive);
      const v3 = synthVoice(inR, Math.min(Math.max(p.baseFreq * 1.50 * invSr, 0), 0.25), coef, p.drive);
      const v4 = synthVoice(inL, Math.min(Math.max(p.baseFreq * 1.667 * invSr, 0), 0.25), coef, p.drive);
      const v5 = synthVoice(inR, Math.min(Math.max(p.baseFreq * 2.00 * invSr, 0), 0.25), coef, p.drive);
      const v6 = synthVoice(inL, Math.min(Math.max(p.baseFreq * 2.25 * invSr, 0), 0.25), coef, p.drive);
      const v7 = synthVoice(inR, Math.min(Math.max(p.baseFreq * 2.50 * invSr, 0), 0.25), coef, p.drive);

      const sumL = 0.25 * (v0 + v2 + v4 + v6);
      const sumR = 0.25 * (v1 + v3 + v5 + v7);
      return bus(sumL, sumR);
    },
    { baseFreq, cutoff, drive },
  );
  return null;
}

export default createPlugin(Poly8SynthChain, {
  name: "Poly8 Synth Chain",
  inputs: ["L", "R"],
  outputs: ["L", "R"],
});
"#;

// ---------------------------------------------------------------------------
// Pass 1: Cousot-Cousot Fixed-Point Interval Analysis
// ---------------------------------------------------------------------------

#[test]
fn pass1_fixpoint_lfo_modulated_delay_elides_saturation() {
    let checked = check_program_from_source("lfo_delay.gedk", SRC_03_LFO_FEEDBACK_DELAY)
        .expect("lfo delay must check");
    let prog = checked.program();
    let fp = prog.functional.as_ref().expect("functional program");
    let compiled = fp.compiled_default.as_ref().expect("compiled default");

    // Verify fixpoint directly on the compiled graph under hard (unbounded raw slider) mode.
    let fx = analyze_fixpoint(&compiled.graph, prog, true);
    assert!(fx.verified_post_fixpoint, "post-fixpoint check must pass");

    // Verify phase RecGroup converges within [0, 1] and delay taps within [64, 128].
    let mut found_phase = false;
    for rg in &compiled.graph.rec_groups {
        let iv = fx.intervals[rg.next[0].0];
        if iv.is_finite_bounded() && iv.min >= -1e-12 && iv.max <= 1.0 + 1e-12 {
            found_phase = true;
        }
    }
    assert!(
        found_phase,
        "expected recursive phase accumulator to prove [0, 1]"
    );

    let mut modulated_delays = 0usize;
    for dp in &compiled.delay_plans {
        assert!(
            dp.elide_saturation,
            "delay node {:?} (max={}) should elide saturation",
            dp.node, dp.max_delay
        );
        if dp.max_delay == 255 {
            modulated_delays += 1;
            if let gedk_fx_compiler::functional::SigNode::Delay { delay, .. } =
                compiled.graph.node(dp.node)
            {
                let tap_iv = fx.intervals[delay.0];
                assert!(
                    tap_iv.is_finite_bounded() && tap_iv.min >= 64.0 - 1e-9 && tap_iv.max <= 128.0 + 1e-9,
                    "expected modulated tap in [64, 128], got {tap_iv:?}"
                );
            }
        }
    }
    assert_eq!(modulated_delays, 2, "expected 2 modulated delays");

    // Verify emitted Rust in default `Optimized` mode has ZERO `gedk_sat_idx(` calls!
    let dsp = checked
        .emit_native_dsp(&NativeDspOptions::default())
        .expect("emit optimized rust");
    let sat_calls = count_non_def_occurrences(&dsp.rust, "gedk_sat_idx(", "fn gedk_sat_idx");
    assert_eq!(
        sat_calls, 0,
        "expected ZERO gedk_sat_idx calls in emitted Rust for LFO feedback delay"
    );
}

#[test]
fn pass1_fixpoint_omitted_max_samples_and_raw_param_soundness() {
    // Case A: slider-bounded increment (NOT hard-clamped) + omitted `maxSamples`.
    // `infer_intervals` (`sliders_unbounded = false`) proves `phase in [0, 1]` and `tap in [64, 128]`
    // so the author can omit `maxSamples`, while `hard_intervals` (`sliders_unbounded = true`)
    // MUST keep `elide_saturation == false` because a raw `set_param` could pass `step = 1000`!
    let slider_bounded = r#"
import { bus, createPlugin, delay, feedback, select, useDsp, useParam } from "gedk/std";

function SliderLfoDelay() {
  const step = useParam({ id: "step", name: "Phase Step", default: 0.001, min: 0.0, max: 0.25, step: 0.0001 });
  useDsp(
    (input: SignalBus<2>, p: { step: Signal }): SignalBus<2> => {
      const phase = feedback((prev: Signal): Signal => {
        const adv = prev + p.step;
        return select(adv >= 1, adv - 1, adv);
      });
      const lfo = 0.5 + 0.5 * Math.sin(2 * Math.PI * phase);
      const tap = 64 + 64 * lfo;
      return bus(delay(input[0], tap), delay(input[1], tap));
    },
    { step },
  );
  return null;
}

export default createPlugin(SliderLfoDelay, {
  name: "SliderLfoDelay",
  inputs: ["L", "R"],
  outputs: ["L", "R"],
});
"#;
    let checked_a = check_program_from_source("slider_lfo.gedk", slider_bounded)
        .expect("omitted maxSamples must succeed when slider-bounded fixpoint converges");
    let compiled_a = checked_a
        .program()
        .functional
        .as_ref()
        .unwrap()
        .compiled_default
        .as_ref()
        .unwrap();
    assert!(!compiled_a.delay_plans.is_empty());
    for dp in &compiled_a.delay_plans {
        assert_eq!(dp.max_delay, 128);
        assert!(
            !dp.elide_saturation,
            "unclamped slider-dependent tap MUST NOT elide saturation under raw set_param"
        );
    }

    // Case B: hard-clamped increment + omitted `maxSamples`.
    // Compiles without `maxSamples` AND elides saturation soundly!
    let hard_clamped = r#"
import { bus, createPlugin, delay, feedback, host, select, useDsp, useParam } from "gedk/std";

function HardClampedLfoDelay() {
  const rate = useParam({ id: "rate", name: "Rate", default: 2.0, min: 0.1, max: 12.0, step: 0.05 });
  useDsp(
    (input: SignalBus<2>, p: { rate: Signal }): SignalBus<2> => {
      const inc = Math.min(Math.max(p.rate / host.sampleRate, 0), 0.25);
      const phase = feedback((prev: Signal): Signal => {
        const adv = prev + inc;
        return select(adv >= 1, adv - 1, adv);
      });
      const lfo = 0.5 + 0.5 * Math.sin(2 * Math.PI * phase);
      const tap = 64 + 64 * lfo;
      return bus(delay(input[0], tap), delay(input[1], tap));
    },
    { rate },
  );
  return null;
}

export default createPlugin(HardClampedLfoDelay, {
  name: "HardClampedLfoDelay",
  inputs: ["L", "R"],
  outputs: ["L", "R"],
});
"#;
    let checked_b = check_program_from_source("hard_lfo.gedk", hard_clamped)
        .expect("hard-clamped omitted maxSamples must compile");
    let compiled_b = checked_b
        .program()
        .functional
        .as_ref()
        .unwrap()
        .compiled_default
        .as_ref()
        .unwrap();
    for dp in &compiled_b.delay_plans {
        assert_eq!(dp.max_delay, 128);
        assert!(
            dp.elide_saturation,
            "hard-clamped LFO delay must elide saturation"
        );
    }
}

#[test]
fn pass1_fixpoint_leaky_integrator_schroeder_comb_and_clamped_feedback() {
    // 1) Leaky integrator: y = 0.9 * prev + 0.1 * clamp(in, -1, 1) -> [-1, 1]
    let leaky = r#"
import { bus, createPlugin, delay, feedback, useDsp } from "gedk/std";

function LeakyDelay() {
  useDsp((input: SignalBus<2>): SignalBus<2> => {
    const x = Math.min(Math.max(input[0], -1), 1);
    const y = feedback((prev: Signal): Signal => 0.9 * prev + 0.1 * x);
    const tap = 32 + 16 * y;
    return bus(delay(input[0], tap), delay(input[1], tap));
  });
  return null;
}

export default createPlugin(LeakyDelay, {
  name: "LeakyDelay",
  inputs: ["L", "R"],
  outputs: ["L", "R"],
});
"#;
    let checked_leaky = check_program_from_source("leaky.gedk", leaky)
        .expect("leaky integrator delay without maxSamples must compile");
    let compiled_leaky = checked_leaky
        .program()
        .functional
        .as_ref()
        .unwrap()
        .compiled_default
        .as_ref()
        .unwrap();
    let fx_leaky = analyze_fixpoint(&compiled_leaky.graph, checked_leaky.program(), true);
    let y_iv = fx_leaky.intervals[compiled_leaky.graph.rec_groups[0].next[0].0];
    assert!(
        y_iv.is_finite_bounded() && y_iv.min >= -1.0 - 1e-6 && y_iv.max <= 1.0 + 1e-6,
        "leaky integrator should converge to [-1, 1], got {y_iv:?}"
    );
    for dp in &compiled_leaky.delay_plans {
        assert!(dp.elide_saturation, "leaky-modulated delay should elide saturation");
    }

    // 2) Clamped feedback loop: y = clamp(prev * 1.2 + in, 0, 100) -> [0, 100]
    let clamped = r#"
import { bus, createPlugin, delay, feedback, useDsp } from "gedk/std";

function ClampedFbDelay() {
  useDsp((input: SignalBus<2>): SignalBus<2> => {
    const y = feedback((prev: Signal): Signal => Math.min(Math.max(prev * 1.2 + input[0], 0), 100));
    return bus(delay(input[0], y), delay(input[1], y));
  });
  return null;
}

export default createPlugin(ClampedFbDelay, {
  name: "ClampedFbDelay",
  inputs: ["L", "R"],
  outputs: ["L", "R"],
});
"#;
    let checked_clamped = check_program_from_source("clamped.gedk", clamped)
        .expect("clamped feedback delay without maxSamples must compile");
    let compiled_clamped = checked_clamped
        .program()
        .functional
        .as_ref()
        .unwrap()
        .compiled_default
        .as_ref()
        .unwrap();
    for dp in &compiled_clamped.delay_plans {
        assert_eq!(dp.max_delay, 100);
        assert!(dp.elide_saturation, "clamped feedback delay should elide saturation");
    }

    // 3) Schroeder FDN comb reverb: all 4 combs elide saturation & zero gedk_sat_idx calls
    let checked_fdn = check_program_from_source("fdn.gedk", SRC_05_SCHROEDER_FDN_REVERB)
        .expect("schroeder fdn must compile");
    let compiled_fdn = checked_fdn
        .program()
        .functional
        .as_ref()
        .unwrap()
        .compiled_default
        .as_ref()
        .unwrap();
    assert_eq!(compiled_fdn.delay_plans.len(), 4);
    for dp in &compiled_fdn.delay_plans {
        assert!(dp.elide_saturation, "schroeder comb should elide saturation");
    }
    let dsp_fdn = checked_fdn
        .emit_native_dsp(&NativeDspOptions::default())
        .expect("emit fdn");
    assert_eq!(
        count_non_def_occurrences(&dsp_fdn.rust, "gedk_sat_idx(", "fn gedk_sat_idx"),
        0
    );
}

#[test]
fn pass1_fixpoint_divergent_feedback_stays_unbounded() {
    // 1) Divergent exponential growth `prev * 1.5 + in` without maxSamples -> MUST fail
    let div_unbounded = r#"
import { bus, createPlugin, delay, feedback, useDsp } from "gedk/std";

function DivDelay() {
  useDsp((input: SignalBus<2>): SignalBus<2> => {
    const y = feedback((prev: Signal): Signal => prev * 1.5 + input[0]);
    return bus(delay(input[0], y), input[1]);
  });
  return null;
}

export default createPlugin(DivDelay, { name: "DivDelay", inputs: ["L", "R"], outputs: ["L", "R"] });
"#;
    let err = check_program_from_source("div.gedk", div_unbounded)
        .expect_err("divergent feedback delay without maxSamples must fail");
    assert!(
        err.iter()
            .any(|d| d.severity == Severity::Error && d.code.as_deref() == Some("functional-unbounded-delay")),
        "expected functional-unbounded-delay, got: {err:?}"
    );

    // 2) Same divergent feedback WITH explicit maxSamples -> compiles, MUST NOT elide saturation!
    let div_explicit = r#"
import { bus, createPlugin, delay, feedback, useDsp } from "gedk/std";

function DivDelayCapped() {
  useDsp((input: SignalBus<2>): SignalBus<2> => {
    const y = feedback((prev: Signal): Signal => prev * 1.5 + input[0]);
    return bus(delay(input[0], y, 128), input[1]);
  });
  return null;
}

export default createPlugin(DivDelayCapped, { name: "DivDelayCapped", inputs: ["L", "R"], outputs: ["L", "R"] });
"#;
    let checked = check_program_from_source("div_cap.gedk", div_explicit)
        .expect("explicit maxSamples compiles");
    let compiled = checked
        .program()
        .functional
        .as_ref()
        .unwrap()
        .compiled_default
        .as_ref()
        .unwrap();
    assert!(!compiled.delay_plans[0].elide_saturation);

    // 3) Unwrapped monotonic ramp `prev + 1` -> conservatively stays unbounded!
    let ramp = r#"
import { bus, createPlugin, delay, feedback, useDsp } from "gedk/std";

function RampDelay() {
  useDsp((input: SignalBus<2>): SignalBus<2> => {
    const y = feedback((prev: Signal): Signal => prev + 1);
    return bus(delay(input[0], y), input[1]);
  });
  return null;
}

export default createPlugin(RampDelay, { name: "RampDelay", inputs: ["L", "R"], outputs: ["L", "R"] });
"#;
    let err_ramp = check_program_from_source("ramp.gedk", ramp)
        .expect_err("unwrapped ramp delay without maxSamples must fail");
    assert!(
        err_ramp
            .iter()
            .any(|d| d.severity == Severity::Error && d.code.as_deref() == Some("functional-unbounded-delay")),
        "expected functional-unbounded-delay, got: {err_ramp:?}"
    );
}

// ---------------------------------------------------------------------------
// Pass 2: Spill-Free Isolated SoaLanes Codegen — 0-ULP Bit-Exact Parity
// ---------------------------------------------------------------------------

#[test]
fn pass2_optimized_isolated_soa_zero_ulp_bit_exact_across_block_splits() {
    assert_eq!(FunctionalOptMode::default(), FunctionalOptMode::Optimized);

    let cases: [(&str, &str, usize, usize); 5] = [
        ("one_pole", SRC_02_ONE_POLE_SMOOTH, 2, 2),
        ("lfo_delay", SRC_03_LFO_FEEDBACK_DELAY, 2, 2),
        ("quad_svf", SRC_04_QUAD_RESONANT_SVF, 4, 4),
        ("fdn", SRC_05_SCHROEDER_FDN_REVERB, 2, 2),
        ("poly8", SRC_06_POLY8_SYNTH_CHAIN, 2, 2),
    ];

    let mut file_storage: Vec<(String, String)> = Vec::new();
    let mut interp_expected: Vec<Vec<Vec<u64>>> = Vec::new();

    const TOTAL_FRAMES: usize = 512;
    const MID_FRAME: usize = 257;

    // Deterministic stimulus generator matching the runner's stimulus bit-for-bit.
    let gen_input = |ch: usize, i: usize| -> f64 {
        let t = i as f64;
        let phase = (ch as f64 + 1.0) * 0.137;
        0.35 * f64::sin(t * 0.041 * (ch as f64 + 1.0) + phase)
            + 0.2 * f64::cos(t * 0.173 - phase)
    };

    for (name, src, n_in, n_out) in cases {
        let dsp_unopt = compile_native_rust_dsp_from_source(
            &format!("{name}.gedk"),
            src,
            &opts_with_mode(FunctionalOptMode::Unoptimized),
        )
        .expect("emit unoptimized");
        let dsp_opt = compile_native_rust_dsp_from_source(
            &format!("{name}.gedk"),
            src,
            &opts_with_mode(FunctionalOptMode::Optimized),
        )
        .expect("emit optimized");

        if name == "quad_svf" {
            assert!(
                dsp_opt.rust.contains("fn gedk_soa_stage_0("),
                "quad SVF Optimized should emit isolated gedk_soa_stage_0 helper"
            );
            assert!(
                !dsp_opt.rust.contains("gedk_soa_lss_direct_0"),
                "Optimized mode must NOT use FastMath LSS reassociation"
            );
        }
        if name == "poly8" {
            assert!(
                dsp_opt.rust.contains("fn gedk_soa_stage_0(")
                    && dsp_opt.rust.contains("fn gedk_soa_lane_0("),
                "poly8 Optimized should emit isolated SoA + per-lane libm helpers"
            );
        }

        file_storage.push((format!("{name}_unopt.rs"), dsp_unopt.rust));
        file_storage.push((format!("{name}_opt.rs"), dsp_opt.rust));

        // Run GraphInterpreter directly in-process as ground truth.
        let checked_interp =
            check_program_from_source(&format!("{name}.gedk"), src).expect("check interp");
        let mut interp =
            GraphInterpreter::from_checked(&checked_interp, &NativeDspOptions::default())
                .expect("build interpreter");
        interp.init(48_000.0);
        interp.apply_sliders();

        let inputs: Vec<Vec<f64>> = (0..n_in)
            .map(|ch| (0..TOTAL_FRAMES).map(|i| gen_input(ch, i)).collect())
            .collect();
        let mut outs: Vec<Vec<f64>> = vec![vec![0.0; TOTAL_FRAMES]; n_out];

        // First segment 0..MID_FRAME, then change param 0 mid-stream, then MID_FRAME..TOTAL_FRAMES.
        {
            let in_refs: Vec<&[f64]> = inputs.iter().map(|v| &v[..MID_FRAME]).collect();
            let mut out_refs: Vec<&mut [f64]> = outs.iter_mut().map(|v| &mut v[..MID_FRAME]).collect();
            interp.process_block(&in_refs, &mut out_refs, MID_FRAME);
        }
        let p0_new = interp.get_param(0) * 1.15;
        interp.set_param(0, p0_new);
        interp.apply_sliders();
        {
            let rem = TOTAL_FRAMES - MID_FRAME;
            let in_refs: Vec<&[f64]> = inputs.iter().map(|v| &v[MID_FRAME..]).collect();
            let mut out_refs: Vec<&mut [f64]> = outs.iter_mut().map(|v| &mut v[MID_FRAME..]).collect();
            interp.process_block(&in_refs, &mut out_refs, rem);
        }

        let bits: Vec<Vec<u64>> = outs
            .iter()
            .map(|ch| ch.iter().map(|v| v.to_bits()).collect())
            .collect();
        interp_expected.push(bits);
    }

    // Build a single Rust test runner that executes all 5 effects in Unoptimized, Optimized
    // (varied block splits), and Optimized::process_sample, printing raw bit checksums and
    // asserting 0-ULP bit-exact equality!
    let mut main_src = String::new();
    for (name, _, _, _) in cases {
        main_src.push_str(&format!("mod {name}_unopt;\nmod {name}_opt;\n"));
    }
    main_src.push_str(
        r#"
fn gen_input(ch: usize, i: usize) -> f64 {
    let t = i as f64;
    let phase = (ch as f64 + 1.0) * 0.137;
    0.35 * f64::sin(t * 0.041 * (ch as f64 + 1.0) + phase)
        + 0.2 * f64::cos(t * 0.173 - phase)
}

macro_rules! verify_zero_ulp {
    ($label:expr, $unopt_mod:ident, $opt_mod:ident, $n_in:expr, $n_out:expr) => {{
        const TOTAL: usize = 512;
        const MID: usize = 257;
        let inputs: Vec<Vec<f64>> = (0..$n_in)
            .map(|ch| (0..TOTAL).map(|i| gen_input(ch, i)).collect())
            .collect();

        // 1) Unoptimized reference (two blocks split at MID)
        let mut u = $unopt_mod::Dsp::new();
        u.init(48_000.0);
        u.apply_sliders();
        let mut out_u = vec![vec![0.0_f64; TOTAL]; $n_out];
        {
            let ir: Vec<&[f64]> = inputs.iter().map(|v| &v[..MID]).collect();
            let mut or: Vec<&mut [f64]> = out_u.iter_mut().map(|v| &mut v[..MID]).collect();
            u.process_block(&ir, &mut or, MID);
        }
        let p0_new = u.get_param(0) * 1.15;
        u.set_param(0, p0_new);
        u.apply_sliders();
        {
            let ir: Vec<&[f64]> = inputs.iter().map(|v| &v[MID..]).collect();
            let mut or: Vec<&mut [f64]> = out_u.iter_mut().map(|v| &mut v[MID..]).collect();
            u.process_block(&ir, &mut or, TOTAL - MID);
        }

        // 2) Optimized across irregular block splits
        let mut o = $opt_mod::Dsp::new();
        o.init(48_000.0);
        o.apply_sliders();
        let mut out_o = vec![vec![0.0_f64; TOTAL]; $n_out];
        let splits_a = [1usize, 3, 7, 13, 31, 32, 33, 64, 73];
        let mut pos = 0usize;
        for &sz in &splits_a {
            let n = sz.min(MID - pos);
            let ir: Vec<&[f64]> = inputs.iter().map(|v| &v[pos..pos + n]).collect();
            let mut or: Vec<&mut [f64]> = out_o.iter_mut().map(|v| &mut v[pos..pos + n]).collect();
            o.process_block(&ir, &mut or, n);
            pos += n;
        }
        assert_eq!(pos, MID);
        o.set_param(0, p0_new);
        o.apply_sliders();
        let splits_b = [2usize, 5, 19, 31, 32, 33, 64, 69];
        for &sz in &splits_b {
            let n = sz.min(TOTAL - pos);
            let ir: Vec<&[f64]> = inputs.iter().map(|v| &v[pos..pos + n]).collect();
            let mut or: Vec<&mut [f64]> = out_o.iter_mut().map(|v| &mut v[pos..pos + n]).collect();
            o.process_block(&ir, &mut or, n);
            pos += n;
        }
        assert_eq!(pos, TOTAL);

        // 3) Optimized process_sample
        let mut s = $opt_mod::Dsp::new();
        s.init(48_000.0);
        s.apply_sliders();
        let mut out_s = vec![vec![0.0_f64; TOTAL]; $n_out];
        let mut in_f = [0.0_f64; $n_in];
        let mut out_f = [0.0_f64; $n_out];
        for i in 0..TOTAL {
            if i == MID {
                s.set_param(0, p0_new);
                s.apply_sliders();
            }
            for ch in 0..$n_in { in_f[ch] = inputs[ch][i]; }
            s.process_sample(&in_f, &mut out_f);
            for ch in 0..$n_out { out_s[ch][i] = out_f[ch]; }
        }

        // Assert 0-ULP bit-identical across all three AND emit exact XOR+sum hash for GraphInterpreter check!
        for ch in 0..$n_out {
            let mut h: u64 = 0xcbf29ce484222325;
            for i in 0..TOTAL {
                let bu = out_u[ch][i].to_bits();
                let bo = out_o[ch][i].to_bits();
                let bs = out_s[ch][i].to_bits();
                assert_eq!(
                    bo, bu,
                    "{} ch {} frame {}: Optimized block ({:016x} = {}) != Unoptimized ({:016x} = {})",
                    $label, ch, i, bo, out_o[ch][i], bu, out_u[ch][i]
                );
                assert_eq!(
                    bs, bu,
                    "{} ch {} frame {}: Optimized sample ({:016x} = {}) != Unoptimized ({:016x} = {})",
                    $label, ch, i, bs, out_s[ch][i], bu, out_u[ch][i]
                );
                h ^= bo;
                h = h.wrapping_mul(0x100000001b3);
            }
            println!("{} {} {:016x}", $label, ch, h);
        }
    }};
}

fn main() {
    verify_zero_ulp!("one_pole", one_pole_unopt, one_pole_opt, 2, 2);
    verify_zero_ulp!("lfo_delay", lfo_delay_unopt, lfo_delay_opt, 2, 2);
    verify_zero_ulp!("quad_svf", quad_svf_unopt, quad_svf_opt, 4, 4);
    verify_zero_ulp!("fdn", fdn_unopt, fdn_opt, 2, 2);
    verify_zero_ulp!("poly8", poly8_unopt, poly8_opt, 2, 2);
}
"#,
    );

    let files_ref: Vec<(&str, &str)> = file_storage
        .iter()
        .map(|(k, v)| (k.as_str(), v.as_str()))
        .collect();
    let stdout = compile_and_run_rustc("pass2_zero_ulp", &files_ref, &main_src);

    // Cross-check FNV-1a bit hashes against GraphInterpreter!
    let mut expected_lines = Vec::new();
    for ((name, _, _, n_out), ch_bits) in cases.iter().zip(&interp_expected) {
        for (ch, bits) in ch_bits.iter().enumerate().take(*n_out) {
            let mut h: u64 = 0xcbf29ce484222325;
            for &b in bits {
                h ^= b;
                h = h.wrapping_mul(0x100000001b3);
            }
            expected_lines.push(format!("{name} {ch} {h:016x}"));
        }
    }
    let got_lines: Vec<&str> = stdout.lines().collect();
    assert_eq!(
        got_lines,
        expected_lines.iter().map(String::as_str).collect::<Vec<_>>(),
        "Optimized compiled Rust must match GraphInterpreter 0-ULP bit-for-bit"
    );
}

// ---------------------------------------------------------------------------
// Pass 3: FunctionalOptMode::FastMath — Lookahead-4 1-Pole, LSS SVF & FMA
// ---------------------------------------------------------------------------

#[test]
fn pass3_fast_math_lookahead_1p_smooth3_sismo_and_stage_level() {
    let src_sismo_postscale = r#"
import { bus, createPlugin, feedback, host, useDsp, useParam } from "gedk/std";

function SiSmoothPost() {
  const cutoff = useParam({ id: "cutoff", name: "Cutoff", default: 1200, min: 40, max: 16000, scale: "log" });
  const gain = useParam({ id: "gain", name: "Gain", default: 0.75, min: 0.1, max: 2.0, step: 0.01 });
  useDsp(
    (input: SignalBus<2>, p: { cutoff: Signal; gain: Signal }): SignalBus<2> => {
      const c = Math.exp((-2 * Math.PI * p.cutoff) / host.sampleRate);
      const b = 1 - c;
      const yL = feedback((prev: Signal): Signal => b * input[0] + c * prev);
      const yR = feedback((prev: Signal): Signal => b * input[1] + c * prev);
      return bus(yL * p.gain, yR * p.gain);
    },
    { cutoff, gain },
  );
  return null;
}

export default createPlugin(SiSmoothPost, { name: "SiSmoothPost", inputs: ["L", "R"], outputs: ["L", "R"] });
"#;

    let src_stage_level_meter = r#"
import { bus, createPlugin, feedback, host, useDsp, useParam } from "gedk/std";

function MeteredSmooth() {
  const cutoff = useParam({ id: "cutoff", name: "Cutoff", default: 1500, min: 40, max: 16000, scale: "log" });
  useDsp(
    (input: SignalBus<2>, p: { cutoff: Signal }) => {
      const c = Math.exp((-2 * Math.PI * p.cutoff) / host.sampleRate);
      const yL = feedback((prev: Signal): Signal => input[0] + c * (prev - input[0]));
      const yR = feedback((prev: Signal): Signal => input[1] + c * (prev - input[1]));
      return { output: bus(yL, yR), report: { gainReductionDb: yL } };
    },
    { cutoff },
  );
  return null;
}

export default createPlugin(MeteredSmooth, { name: "MeteredSmooth", inputs: ["L", "R"], outputs: ["L", "R"] });
"#;

    let variants: [(&str, &str, bool); 3] = [
        ("smooth3", SRC_02_ONE_POLE_SMOOTH, true),
        ("sismo", src_sismo_postscale, true),
        ("staged", src_stage_level_meter, false),
    ];

    let mut files: Vec<(String, String)> = Vec::new();
    for (name, src, expect_whole_block) in variants {
        let checked = check_program_from_source(&format!("{name}.gedk"), src).expect("check");
        let prog = checked.program();
        let fp = prog.functional.as_ref().unwrap();
        let mut diags = Vec::new();
        let fast_cg = opt::compile_fast_math(&fp.raw, prog, 32, &mut diags)
            .expect("compile_fast_math must succeed");
        assert!(fast_cg.fast_math);
        if expect_whole_block {
            assert!(
                fast_cg.lookahead_1p.is_some(),
                "{name} must trigger whole-block Lookahead1pPlan"
            );
        } else {
            assert!(
                fast_cg.lookahead_1p.is_none(),
                "{name} has meter tap so must use stage-level LoopStage::Lookahead1p"
            );
            let cs = fast_cg.chunk_schedule.as_ref().unwrap();
            assert!(
                cs.stages
                    .iter()
                    .any(|st| matches!(st, LoopStage::Lookahead1p { .. })),
                "{name} must contain LoopStage::Lookahead1p"
            );
        }

        let opt_dsp = checked
            .emit_native_dsp(&opts_with_mode(FunctionalOptMode::Optimized))
            .expect("emit opt");
        let fast_dsp = checked
            .emit_native_dsp(&opts_with_mode(FunctionalOptMode::FastMath))
            .expect("emit fast");

        assert!(
            !opt_dsp.rust.contains("gedk_one_pole_la4_hs_f64"),
            "Optimized mode must NOT emit Lookahead-4 helper"
        );
        assert!(
            fast_dsp.rust.contains("gedk_one_pole_la4_hs_f64"),
            "FastMath mode MUST emit gedk_one_pole_la4_hs_f64 for {name}"
        );

        files.push((format!("{name}_opt.rs"), opt_dsp.rust));
        files.push((format!("{name}_fast.rs"), fast_dsp.rust));
    }

    let main_src = r#"
mod smooth3_opt;
mod smooth3_fast;
mod sismo_opt;
mod sismo_fast;
mod staged_opt;
mod staged_fast;

fn gen_input(ch: usize, i: usize) -> f64 {
    let t = i as f64;
    0.6 * f64::sin(t * 0.073 * (ch as f64 + 1.0)) + 0.3 * f64::cos(t * 0.211 + ch as f64)
}

macro_rules! check_1p {
    ($label:expr, $opt_mod:ident, $fast_mod:ident, $tol:expr) => {{
        const TOTAL: usize = 333;
        const MID: usize = 167;
        let inputs: Vec<Vec<f64>> = (0..2)
            .map(|ch| (0..TOTAL).map(|i| gen_input(ch, i)).collect())
            .collect();

        let mut o = $opt_mod::Dsp::new();
        let mut f = $fast_mod::Dsp::new();
        o.init(48_000.0);
        f.init(48_000.0);
        o.apply_sliders();
        f.apply_sliders();

        let mut out_o = vec![vec![0.0_f64; TOTAL]; 2];
        let mut out_f = vec![vec![0.0_f64; TOTAL]; 2];
        // Non-multiple-of-4 splits exercising full 4-wide chunks AND 1/2/3 scalar tails!
        let splits_a = [1usize, 2, 3, 5, 7, 17, 32, 65, 35];
        let mut pos = 0usize;
        for &sz in &splits_a {
            let n = sz.min(MID - pos);
            let ir: Vec<&[f64]> = inputs.iter().map(|v| &v[pos..pos + n]).collect();
            let mut oro: Vec<&mut [f64]> = out_o.iter_mut().map(|v| &mut v[pos..pos + n]).collect();
            let mut orf: Vec<&mut [f64]> = out_f.iter_mut().map(|v| &mut v[pos..pos + n]).collect();
            o.process_block(&ir, &mut oro, n);
            f.process_block(&ir, &mut orf, n);
            pos += n;
        }
        assert_eq!(pos, MID);

        // Mid-stream slider update!
        let new_cut = o.get_param(0) * 1.8;
        o.set_param(0, new_cut);
        f.set_param(0, new_cut);
        o.apply_sliders();
        f.apply_sliders();

        let splits_b = [3usize, 4, 9, 15, 33, 102];
        for &sz in &splits_b {
            let n = sz.min(TOTAL - pos);
            let ir: Vec<&[f64]> = inputs.iter().map(|v| &v[pos..pos + n]).collect();
            let mut oro: Vec<&mut [f64]> = out_o.iter_mut().map(|v| &mut v[pos..pos + n]).collect();
            let mut orf: Vec<&mut [f64]> = out_f.iter_mut().map(|v| &mut v[pos..pos + n]).collect();
            o.process_block(&ir, &mut oro, n);
            f.process_block(&ir, &mut orf, n);
            pos += n;
        }
        assert_eq!(pos, TOTAL);

        let mut max_err = 0.0_f64;
        for ch in 0..2 {
            for i in 0..TOTAL {
                let err = (out_o[ch][i] - out_f[ch][i]).abs();
                if err > max_err { max_err = err; }
            }
        }
        assert!(
            max_err <= $tol,
            "{}: FastMath max_err = {:e} exceeded tolerance {:e}",
            $label, max_err, $tol
        );

        // Also exercise fallback when fewer than 2 input channels are supplied!
        let mut fb_o = vec![vec![0.0_f64; 19]; 2];
        let mut fb_f = vec![vec![0.0_f64; 19]; 2];
        let ir1: [&[f64]; 1] = [&inputs[0][..19]];
        {
            let mut oro: Vec<&mut [f64]> = fb_o.iter_mut().map(|v| v.as_mut_slice()).collect();
            let mut orf: Vec<&mut [f64]> = fb_f.iter_mut().map(|v| v.as_mut_slice()).collect();
            o.process_block(&ir1, &mut oro, 19);
            f.process_block(&ir1, &mut orf, 19);
        }
        for ch in 0..2 {
            for i in 0..19 {
                let err = (fb_o[ch][i] - fb_f[ch][i]).abs();
                assert!(err <= $tol, "{} fallback ch {} i {}: err {:e}", $label, ch, i, err);
            }
        }
    }};
}

fn main() {
    check_1p!("smooth3", smooth3_opt, smooth3_fast, 1e-13);
    check_1p!("sismo", sismo_opt, sismo_fast, 1e-13);
    check_1p!("staged", staged_opt, staged_fast, 1e-13);
}
"#;

    let files_ref: Vec<(&str, &str)> = files.iter().map(|(k, v)| (k.as_str(), v.as_str())).collect();
    compile_and_run_rustc("pass3_lookahead_1p", &files_ref, main_src);
}

#[test]
fn pass3_fast_math_linear_state_space_svf_and_fma_accuracy() {
    // 1) Inspect Quad SVF `FastMath` IR: must normalize to `LinearStateSpace` with fused output!
    let svf_checked =
        check_program_from_source("quad_svf.gedk", SRC_04_QUAD_RESONANT_SVF).expect("check svf");
    let svf_prog = svf_checked.program();
    let svf_fp = svf_prog.functional.as_ref().unwrap();
    let mut diags = Vec::new();
    let svf_fast_cg = opt::compile_fast_math(&svf_fp.raw, svf_prog, 32, &mut diags)
        .expect("compile_fast_math svf");
    let svf_cs = svf_fast_cg.chunk_schedule.as_ref().unwrap();
    let non_leaf_stages: Vec<&LoopStage> = svf_cs
        .stages
        .iter()
        .filter(|st| {
            !matches!(
                st,
                LoopStage::StatelessChunk { nodes }
                    if nodes.iter().all(|&sid| matches!(
                        svf_fast_cg.graph.node(sid),
                        gedk_fx_compiler::functional::SigNode::Input(_)
                            | gedk_fx_compiler::functional::SigNode::Const(_)
                    ))
            )
        })
        .collect();
    assert_eq!(
        non_leaf_stages.len(),
        1,
        "Quad SVF post-stage output should fuse into single LSS SoaLanes stage; got: {non_leaf_stages:#?}"
    );
    let LoopStage::SoaLanes { group, .. } = non_leaf_stages[0] else {
        panic!("expected SoaLanes stage");
    };
    let lss = group
        .linear_ss
        .as_ref()
        .expect("Quad SVF must trigger LinearStateSpace normalization");
    assert!(
        lss.fused_output.is_some(),
        "Quad SVF must fuse lowpass reconstruction into LinearStateSpace::fused_output"
    );

    let cases: [(&str, &str, usize, usize); 4] = [
        ("quad_svf", SRC_04_QUAD_RESONANT_SVF, 4, 4),
        ("lfo_delay", SRC_03_LFO_FEEDBACK_DELAY, 2, 2),
        ("fdn", SRC_05_SCHROEDER_FDN_REVERB, 2, 2),
        ("poly8", SRC_06_POLY8_SYNTH_CHAIN, 2, 2),
    ];

    let mut files: Vec<(String, String)> = Vec::new();
    for (name, src, _, _) in cases {
        let opt_dsp = compile_native_rust_dsp_from_source(
            &format!("{name}.gedk"),
            src,
            &opts_with_mode(FunctionalOptMode::Optimized),
        )
        .expect("emit opt");
        let fast_dsp = compile_native_rust_dsp_from_source(
            &format!("{name}.gedk"),
            src,
            &opts_with_mode(FunctionalOptMode::FastMath),
        )
        .expect("emit fast");

        assert!(
            !opt_dsp.rust.contains(".mul_add("),
            "Optimized mode for {name} must NOT emit mul_add (0-ULP strict)"
        );
        assert!(
            fast_dsp.rust.contains(".mul_add("),
            "FastMath mode for {name} MUST emit mul_add FMA instructions"
        );
        if name == "quad_svf" {
            assert!(
                fast_dsp.rust.contains("fn gedk_soa_lss_direct_0("),
                "Quad SVF FastMath must emit direct whole-block LSS helper"
            );
        }

        files.push((format!("{name}_opt.rs"), opt_dsp.rust));
        files.push((format!("{name}_fast.rs"), fast_dsp.rust));
    }

    let main_src = r#"
mod quad_svf_opt;
mod quad_svf_fast;
mod lfo_delay_opt;
mod lfo_delay_fast;
mod fdn_opt;
mod fdn_fast;
mod poly8_opt;
mod poly8_fast;

fn gen_input(ch: usize, i: usize) -> f64 {
    let t = i as f64;
    let p = (ch as f64 + 1.0) * 0.19;
    0.4 * f64::sin(t * 0.053 * (ch as f64 + 1.0) + p) + 0.25 * f64::cos(t * 0.149 - p)
}

macro_rules! check_fast_vs_opt {
    ($label:expr, $opt_mod:ident, $fast_mod:ident, $n_in:expr, $n_out:expr, $tol:expr) => {{
        const TOTAL: usize = 640;
        const MID: usize = 317;
        let inputs: Vec<Vec<f64>> = (0..$n_in)
            .map(|ch| (0..TOTAL).map(|i| gen_input(ch, i)).collect())
            .collect();

        let mut o = $opt_mod::Dsp::new();
        let mut f = $fast_mod::Dsp::new();
        o.init(48_000.0);
        f.init(48_000.0);
        o.apply_sliders();
        f.apply_sliders();

        let mut out_o = vec![vec![0.0_f64; TOTAL]; $n_out];
        let mut out_f = vec![vec![0.0_f64; TOTAL]; $n_out];

        let splits_a = [1usize, 7, 13, 31, 32, 33, 64, 136];
        let mut pos = 0usize;
        for &sz in &splits_a {
            let n = sz.min(MID - pos);
            let ir: Vec<&[f64]> = inputs.iter().map(|v| &v[pos..pos + n]).collect();
            let mut oro: Vec<&mut [f64]> = out_o.iter_mut().map(|v| &mut v[pos..pos + n]).collect();
            let mut orf: Vec<&mut [f64]> = out_f.iter_mut().map(|v| &mut v[pos..pos + n]).collect();
            o.process_block(&ir, &mut oro, n);
            f.process_block(&ir, &mut orf, n);
            pos += n;
        }
        assert_eq!(pos, MID);

        // Mid-stream parameter update!
        let new_p0 = o.get_param(0) * 1.25;
        o.set_param(0, new_p0);
        f.set_param(0, new_p0);
        o.apply_sliders();
        f.apply_sliders();

        let splits_b = [5usize, 17, 32, 65, 204];
        for &sz in &splits_b {
            let n = sz.min(TOTAL - pos);
            let ir: Vec<&[f64]> = inputs.iter().map(|v| &v[pos..pos + n]).collect();
            let mut oro: Vec<&mut [f64]> = out_o.iter_mut().map(|v| &mut v[pos..pos + n]).collect();
            let mut orf: Vec<&mut [f64]> = out_f.iter_mut().map(|v| &mut v[pos..pos + n]).collect();
            o.process_block(&ir, &mut oro, n);
            f.process_block(&ir, &mut orf, n);
            pos += n;
        }
        assert_eq!(pos, TOTAL);

        let mut max_err = 0.0_f64;
        for ch in 0..$n_out {
            for i in 0..TOTAL {
                let err = (out_o[ch][i] - out_f[ch][i]).abs();
                if err > max_err { max_err = err; }
            }
        }
        assert!(
            max_err <= $tol,
            "{}: FastMath vs Optimized max_err = {:e} > {:e}",
            $label, max_err, $tol
        );

        // Also check FastMath process_sample vs Optimized!
        let mut fs = $fast_mod::Dsp::new();
        fs.init(48_000.0);
        fs.apply_sliders();
        let mut in_f = [0.0_f64; $n_in];
        let mut out_f_s = [0.0_f64; $n_out];
        let mut max_s_err = 0.0_f64;
        for i in 0..TOTAL {
            if i == MID {
                fs.set_param(0, new_p0);
                fs.apply_sliders();
            }
            for ch in 0..$n_in { in_f[ch] = inputs[ch][i]; }
            fs.process_sample(&in_f, &mut out_f_s);
            for ch in 0..$n_out {
                let err = (out_o[ch][i] - out_f_s[ch]).abs();
                if err > max_s_err { max_s_err = err; }
            }
        }
        assert!(
            max_s_err <= $tol,
            "{}: FastMath process_sample max_err = {:e} > {:e}",
            $label, max_s_err, $tol
        );
    }};
}

fn main() {
    check_fast_vs_opt!("quad_svf", quad_svf_opt, quad_svf_fast, 4, 4, 1e-12);
    check_fast_vs_opt!("lfo_delay", lfo_delay_opt, lfo_delay_fast, 2, 2, 1e-12);
    check_fast_vs_opt!("fdn", fdn_opt, fdn_fast, 2, 2, 1e-12);
    check_fast_vs_opt!("poly8", poly8_opt, poly8_fast, 2, 2, 1e-12);

    // Also exercise chunked LSS fallback on Quad SVF when inputs.len() < 4!
    let mut o = quad_svf_opt::Dsp::new();
    let mut f = quad_svf_fast::Dsp::new();
    o.init(48_000.0);
    f.init(48_000.0);
    o.apply_sliders();
    f.apply_sliders();
    let in0: Vec<f64> = (0..77).map(|i| gen_input(0, i)).collect();
    let in1: Vec<f64> = (0..77).map(|i| gen_input(1, i)).collect();
    let ir2: [&[f64]; 2] = [&in0, &in1];
    let mut out_o = vec![vec![0.0_f64; 77]; 4];
    let mut out_f = vec![vec![0.0_f64; 77]; 4];
    {
        let mut oro: Vec<&mut [f64]> = out_o.iter_mut().map(|v| v.as_mut_slice()).collect();
        let mut orf: Vec<&mut [f64]> = out_f.iter_mut().map(|v| v.as_mut_slice()).collect();
        o.process_block(&ir2, &mut oro, 77);
        f.process_block(&ir2, &mut orf, 77);
    }
    for ch in 0..4 {
        for i in 0..77 {
            let err = (out_o[ch][i] - out_f[ch][i]).abs();
            assert!(err <= 1e-12, "quad_svf chunked fallback ch {ch} i {i}: err {err:e}");
        }
    }
}
"#;

    let files_ref: Vec<(&str, &str)> = files.iter().map(|(k, v)| (k.as_str(), v.as_str())).collect();
    compile_and_run_rustc("pass3_lss_and_fma", &files_ref, main_src);
}

#[test]
fn pass3_fast_math_faithful_trig_accuracy_f64_and_f32() {
    fn check_mode<const HW_FMA: bool>(label: &str) {
        // 1) f64 accuracy across [-1e6, 1e6] and up to ±1e9 (target: <= 2e-15; actual <= 1 ULP).
        let mut max_sin_f64 = 0.0_f64;
        let mut max_cos_f64 = 0.0_f64;
        let steps_64: i64 = 100_000;
        for k in -steps_64..=steps_64 {
            let x = (k as f64) * (1.0e6_f64 / (steps_64 as f64));
            max_sin_f64 = max_sin_f64.max((gedk_sin_faithful_f64::<HW_FMA>(x) - x.sin()).abs());
            max_cos_f64 = max_cos_f64.max((gedk_cos_faithful_f64::<HW_FMA>(x) - x.cos()).abs());
        }
        for m in [
            1_i64,
            2,
            7,
            100,
            10_000,
            318_309,
            318_309_886,
            -318_309_886,
        ] {
            let base = (m as f64) * std::f64::consts::PI;
            for delta in [-1e-12, -1e-7, 0.0, 1e-7, 1e-12, std::f64::consts::FRAC_PI_2] {
                let x = base + delta;
                max_sin_f64 =
                    max_sin_f64.max((gedk_sin_faithful_f64::<HW_FMA>(x) - x.sin()).abs());
                max_cos_f64 =
                    max_cos_f64.max((gedk_cos_faithful_f64::<HW_FMA>(x) - x.cos()).abs());
            }
        }
        assert!(
            max_sin_f64 <= 2e-15,
            "gedk_sin_faithful_f64[{label}] max_err = {max_sin_f64:e} > 2e-15"
        );
        assert!(
            max_cos_f64 <= 2e-15,
            "gedk_cos_faithful_f64[{label}] max_err = {max_cos_f64:e} > 2e-15"
        );

        // f64 special values: ±0, NaN, ±Inf.
        assert_eq!(
            gedk_sin_faithful_f64::<HW_FMA>(0.0_f64).to_bits(),
            0.0_f64.to_bits()
        );
        assert_eq!(
            gedk_sin_faithful_f64::<HW_FMA>(-0.0_f64).to_bits(),
            (-0.0_f64).to_bits()
        );
        assert_eq!(gedk_cos_faithful_f64::<HW_FMA>(0.0_f64), 1.0_f64);
        assert_eq!(gedk_cos_faithful_f64::<HW_FMA>(-0.0_f64), 1.0_f64);
        assert!(gedk_sin_faithful_f64::<HW_FMA>(f64::NAN).is_nan());
        assert!(gedk_cos_faithful_f64::<HW_FMA>(f64::NAN).is_nan());
        assert!(gedk_sin_faithful_f64::<HW_FMA>(f64::INFINITY).is_nan());
        assert!(gedk_cos_faithful_f64::<HW_FMA>(f64::INFINITY).is_nan());
        assert!(gedk_sin_faithful_f64::<HW_FMA>(f64::NEG_INFINITY).is_nan());
        assert!(gedk_cos_faithful_f64::<HW_FMA>(f64::NEG_INFINITY).is_nan());

        // 2) f32 accuracy across [-32768, 32768] (target: <= 5e-7; actual <= 1 ULP).
        let mut max_sin_f32 = 0.0_f32;
        let mut max_cos_f32 = 0.0_f32;
        let steps_32: i32 = 65_536;
        for k in -steps_32..=steps_32 {
            let x = (k as f32) * (32_768.0_f32 / (steps_32 as f32));
            max_sin_f32 = max_sin_f32.max((gedk_sin_faithful_f32::<HW_FMA>(x) - x.sin()).abs());
            max_cos_f32 = max_cos_f32.max((gedk_cos_faithful_f32::<HW_FMA>(x) - x.cos()).abs());
        }
        assert!(
            max_sin_f32 <= 5e-7,
            "gedk_sin_faithful_f32[{label}] max_err = {max_sin_f32:e} > 5e-7"
        );
        assert!(
            max_cos_f32 <= 5e-7,
            "gedk_cos_faithful_f32[{label}] max_err = {max_cos_f32:e} > 5e-7"
        );

        // f32 special values: ±0, NaN, ±Inf.
        assert_eq!(
            gedk_sin_faithful_f32::<HW_FMA>(0.0_f32).to_bits(),
            0.0_f32.to_bits()
        );
        assert_eq!(
            gedk_sin_faithful_f32::<HW_FMA>(-0.0_f32).to_bits(),
            (-0.0_f32).to_bits()
        );
        assert_eq!(gedk_cos_faithful_f32::<HW_FMA>(0.0_f32), 1.0_f32);
        assert_eq!(gedk_cos_faithful_f32::<HW_FMA>(-0.0_f32), 1.0_f32);
        assert!(gedk_sin_faithful_f32::<HW_FMA>(f32::NAN).is_nan());
        assert!(gedk_cos_faithful_f32::<HW_FMA>(f32::NAN).is_nan());
        assert!(gedk_sin_faithful_f32::<HW_FMA>(f32::INFINITY).is_nan());
        assert!(gedk_cos_faithful_f32::<HW_FMA>(f32::INFINITY).is_nan());
        assert!(gedk_sin_faithful_f32::<HW_FMA>(f32::NEG_INFINITY).is_nan());
        assert!(gedk_cos_faithful_f32::<HW_FMA>(f32::NEG_INFINITY).is_nan());
    }

    check_mode::<true>("fma");
    check_mode::<false>("no_fma");

    // 3) Verify selective prelude emission produces zero dead-code warnings under `-D dead_code`.
    let mut only_sin64 = String::new();
    emit_faithful_trig_prelude(true, false, false, false, &mut only_sin64);
    assert!(only_sin64.contains("fn gedk_sin_faithful_small_f64<"));
    assert!(only_sin64.contains("fn gedk_sin_faithful_f64<"));
    assert!(!only_sin64.contains("fn gedk_cos_faithful_f64<"));
    assert!(!only_sin64.contains("fn gedk_sin_faithful_f32<"));
    assert!(!only_sin64.contains("fn gedk_cos_faithful_f32<"));

    let mut all_prelude = String::new();
    emit_faithful_trig_prelude(true, true, true, true, &mut all_prelude);
    let check_main = format!(
        "#![deny(dead_code)]\n{all_prelude}\nfn main() {{\n\
         let s64 = gedk_sin_faithful_f64::<false>(1.23456789);\n\
         let c64 = gedk_cos_faithful_f64::<false>(1.23456789);\n\
         let s32 = gedk_sin_faithful_f32::<false>(1.2345679_f32);\n\
         let c32 = gedk_cos_faithful_f32::<false>(1.2345679_f32);\n\
         let s64_fma = gedk_sin_faithful_f64::<true>(1.23456789);\n\
         let c64_fma = gedk_cos_faithful_f64::<true>(1.23456789);\n\
         let s32_fma = gedk_sin_faithful_f32::<true>(1.2345679_f32);\n\
         let c32_fma = gedk_cos_faithful_f32::<true>(1.2345679_f32);\n\
         assert!((s64 - 1.23456789_f64.sin()).abs() <= 2e-15);\n\
         assert!((c64 - 1.23456789_f64.cos()).abs() <= 2e-15);\n\
         assert!((s32 - 1.2345679_f32.sin()).abs() <= 5e-7);\n\
         assert!((c32 - 1.2345679_f32.cos()).abs() <= 5e-7);\n\
         assert!((s64_fma - 1.23456789_f64.sin()).abs() <= 2e-15);\n\
         assert!((c64_fma - 1.23456789_f64.cos()).abs() <= 2e-15);\n\
         assert!((s32_fma - 1.2345679_f32.sin()).abs() <= 5e-7);\n\
         assert!((c32_fma - 1.2345679_f32.cos()).abs() <= 5e-7);\n\
         }}\n"
    );
    let dir = fresh_temp_dir("faithful_trig_prelude_zero_dead_code");
    let main_path = dir.join("main.rs");
    let bin_path = dir.join("runner");
    fs::write(&main_path, check_main).expect("write prelude test");
    let output = Command::new("rustc")
        .arg("-C")
        .arg("opt-level=3")
        .arg("-D")
        .arg("dead_code")
        .arg(&main_path)
        .arg("-o")
        .arg(&bin_path)
        .output()
        .expect("invoke rustc");
    assert!(
        output.status.success(),
        "faithful trig prelude failed -D dead_code:\n{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let run = Command::new(&bin_path).output().expect("run prelude test");
    let _ = fs::remove_dir_all(&dir);
    assert!(run.status.success());
}

#[test]
fn pass3_fast_math_lfo_delay_sin_cos_codegen_and_interpreter_parity() {
    const SRC_QUAD_LFO_DELAY: &str = r#"
import { bus, createPlugin, delay, feedback, host, select, useDsp, useParam } from "gedk/std";

function QuadLfoDelay() {
  const rate = useParam({ id: "rate", name: "Rate", default: 3.1, min: 0.1, max: 12.0, step: 0.05 });
  const fb = useParam({ id: "fb", name: "Feedback", default: 0.4, min: 0, max: 0.85, step: 0.01 });
  useDsp(
    (input: SignalBus<2>, p: { rate: Signal; fb: Signal }): SignalBus<2> => {
      const inc = Math.min(Math.max(p.rate / host.sampleRate, 0), 0.25);
      const phase = feedback((prev: Signal): Signal => {
        const adv = prev + inc;
        return select(adv >= 1, adv - 1, adv);
      });
      const ang = 2 * Math.PI * phase;
      const tapL = 64 + 48 * (0.5 + 0.5 * Math.sin(ang));
      const tapR = 64 + 48 * (0.5 + 0.5 * Math.cos(ang));
      const wetL = feedback((prev: Signal): Signal => delay(input[0] + prev * p.fb, tapL, 255));
      const wetR = feedback((prev: Signal): Signal => delay(input[1] + prev * p.fb, tapR, 255));
      return bus(0.5 * (input[0] + wetL), 0.5 * (input[1] + wetR));
    },
    { rate, fb },
  );
  return null;
}

export default createPlugin(QuadLfoDelay, {
  name: "Quad LFO Delay",
  inputs: ["L", "R"],
  outputs: ["L", "R"],
});
"#;

    // 1) Inspect codegen for fx03 (sin-only), quadrature LFO (sin+cos), and fx06 (poly8 SoA).
    let fx03_opt = compile_native_rust_dsp_from_source(
        "03_lfo_feedback_delay.gedk",
        SRC_03_LFO_FEEDBACK_DELAY,
        &opts_with_mode(FunctionalOptMode::Optimized),
    )
    .expect("emit fx03 opt");
    let fx03_fast = compile_native_rust_dsp_from_source(
        "03_lfo_feedback_delay.gedk",
        SRC_03_LFO_FEEDBACK_DELAY,
        &opts_with_mode(FunctionalOptMode::FastMath),
    )
    .expect("emit fx03 fast");

    assert!(
        fx03_opt.rust.contains("f64::sin("),
        "Optimized mode must preserve exact libm f64::sin"
    );
    assert!(
        !fx03_opt.rust.contains("gedk_sin_faithful_f64"),
        "Optimized mode must NOT emit gedk_sin_faithful_f64"
    );
    assert!(
        fx03_fast.rust.contains("fn gedk_sin_faithful_f64<")
            && count_non_def_occurrences(&fx03_fast.rust, "gedk_sin_faithful_f64::<", "fn ") >= 2,
        "FastMath mode must emit and call gedk_sin_faithful_f64 in both process_sample and process_block"
    );
    assert!(
        !fx03_fast.rust.contains("f64::sin(") && !fx03_fast.rust.contains(".sin("),
        "FastMath mode for fx03 must have zero libm sin calls"
    );
    assert!(
        !fx03_fast.rust.contains("gedk_cos_faithful_f64")
            && !fx03_fast.rust.contains("gedk_sin_faithful_f32")
            && !fx03_fast.rust.contains("gedk_cos_faithful_f32"),
        "FastMath prelude must NOT emit unreferenced cos/f32 helpers"
    );

    let quad_opt = compile_native_rust_dsp_from_source(
        "quad_lfo_delay.gedk",
        SRC_QUAD_LFO_DELAY,
        &opts_with_mode(FunctionalOptMode::Optimized),
    )
    .expect("emit quad opt");
    let quad_fast = compile_native_rust_dsp_from_source(
        "quad_lfo_delay.gedk",
        SRC_QUAD_LFO_DELAY,
        &opts_with_mode(FunctionalOptMode::FastMath),
    )
    .expect("emit quad fast");
    assert!(quad_opt.rust.contains("f64::sin(") && quad_opt.rust.contains("f64::cos("));
    assert!(
        quad_fast.rust.contains("fn gedk_sin_faithful_f64<")
            && quad_fast.rust.contains("fn gedk_cos_faithful_f64<")
            && !quad_fast.rust.contains("f64::sin(")
            && !quad_fast.rust.contains("f64::cos("),
        "FastMath quadrature LFO must lower both sin and cos to branchless faithful helpers"
    );

    let poly8_fast = compile_native_rust_dsp_from_source(
        "06_poly8_synth_chain.gedk",
        SRC_06_POLY8_SYNTH_CHAIN,
        &opts_with_mode(FunctionalOptMode::FastMath),
    )
    .expect("emit poly8 fast");
    assert!(
        poly8_fast.rust.contains("fn gedk_sin_faithful_f64<")
            && !poly8_fast.rust.contains("f64::sin(")
            && poly8_fast.rust.contains("fn gedk_soa_stage_0(")
            && !poly8_fast.rust.contains("fn gedk_soa_lane_0("),
        "poly8 FastMath should lower sin to gedk_sin_faithful_f64 and stay in vectorized SoA stage"
    );

    // 2) Run GraphInterpreter as ground truth for fx03, quad_lfo, and poly8, then verify
    // compiled Optimized (0-ULP) and FastMath (<= 1e-12) outputs against GraphInterpreter!
    const TOTAL: usize = 512;
    const MID: usize = 257;
    let gen_input = |ch: usize, i: usize| -> f64 {
        let t = i as f64;
        let p = (ch as f64 + 1.0) * 0.23;
        0.45 * f64::sin(t * 0.061 * (ch as f64 + 1.0) + p) + 0.2 * f64::cos(t * 0.173 - p)
    };
    let inputs: Vec<Vec<f64>> = (0..2)
        .map(|ch| (0..TOTAL).map(|i| gen_input(ch, i)).collect())
        .collect();

    let eval_interp = |name: &str, src: &str| -> Vec<Vec<f64>> {
        let checked = check_program_from_source(name, src).expect("check interp");
        let mut interp =
            GraphInterpreter::from_checked(&checked, &NativeDspOptions::default()).expect("interp");
        interp.init(48_000.0);
        interp.apply_sliders();
        let mut outs = vec![vec![0.0_f64; TOTAL]; 2];
        let mut in_f = [0.0_f64; 2];
        let mut out_f = [0.0_f64; 2];
        for i in 0..TOTAL {
            if i == MID {
                let p0_new = interp.get_param(0) * 1.4;
                interp.set_param(0, p0_new);
                interp.apply_sliders();
            }
            in_f[0] = inputs[0][i];
            in_f[1] = inputs[1][i];
            interp.process_sample(&in_f, &mut out_f);
            outs[0][i] = out_f[0];
            outs[1][i] = out_f[1];
        }
        outs
    };

    let ref_fx03 = eval_interp("03_lfo_feedback_delay.gedk", SRC_03_LFO_FEEDBACK_DELAY);
    let ref_quad = eval_interp("quad_lfo_delay.gedk", SRC_QUAD_LFO_DELAY);
    let ref_poly8 = eval_interp("06_poly8_synth_chain.gedk", SRC_06_POLY8_SYNTH_CHAIN);

    let encode_ref = |name: &str, data: &[Vec<f64>]| -> String {
        let mut s = format!("const {name}: [[f64; {TOTAL}]; 2] = [\n");
        for ch in data {
            s.push_str("    [");
            for (idx, &v) in ch.iter().enumerate() {
                if idx > 0 {
                    s.push_str(", ");
                }
                s.push_str(&format!("f64::from_bits(0x{:016x}_u64)", v.to_bits()));
            }
            s.push_str("],\n");
        }
        s.push_str("];\n");
        s
    };

    let ref_consts = format!(
        "{}\n{}\n{}\n",
        encode_ref("REF_FX03", &ref_fx03),
        encode_ref("REF_QUAD", &ref_quad),
        encode_ref("REF_POLY8", &ref_poly8),
    );

    let main_src = format!(
        r#"
mod fx03_opt;
mod fx03_fast;
mod quad_opt;
mod quad_fast;
mod poly8_fast;

{ref_consts}

fn gen_input(ch: usize, i: usize) -> f64 {{
    let t = i as f64;
    let p = (ch as f64 + 1.0) * 0.23;
    0.45 * f64::sin(t * 0.061 * (ch as f64 + 1.0) + p) + 0.2 * f64::cos(t * 0.173 - p)
}}

macro_rules! verify_against_interp {{
    ($label:expr, $mod_name:ident, $ref_arr:expr, $tol:expr, $bit_exact:expr) => {{{{
        const TOTAL: usize = {TOTAL};
        const MID: usize = {MID};
        let inputs: Vec<Vec<f64>> = (0..2)
            .map(|ch| (0..TOTAL).map(|i| gen_input(ch, i)).collect())
            .collect();

        let mut d = $mod_name::Dsp::new();
        d.init(48_000.0);
        d.apply_sliders();
        let mut out_b = vec![vec![0.0_f64; TOTAL]; 2];
        let mut pos = 0usize;
        for &sz in &[1usize, 7, 19, 32, 65, 133] {{
            let n = sz.min(MID - pos);
            let ir: [&[f64]; 2] = [&inputs[0][pos..pos + n], &inputs[1][pos..pos + n]];
            let (o0, o1) = out_b.split_at_mut(1);
            let mut or: [&mut [f64]; 2] = [&mut o0[0][pos..pos + n], &mut o1[0][pos..pos + n]];
            d.process_block(&ir, &mut or, n);
            pos += n;
        }}
        assert_eq!(pos, MID);
        let p0_new = d.get_param(0) * 1.4;
        d.set_param(0, p0_new);
        d.apply_sliders();
        for &sz in &[5usize, 13, 33, 64, 140] {{
            let n = sz.min(TOTAL - pos);
            let ir: [&[f64]; 2] = [&inputs[0][pos..pos + n], &inputs[1][pos..pos + n]];
            let (o0, o1) = out_b.split_at_mut(1);
            let mut or: [&mut [f64]; 2] = [&mut o0[0][pos..pos + n], &mut o1[0][pos..pos + n]];
            d.process_block(&ir, &mut or, n);
            pos += n;
        }}
        assert_eq!(pos, TOTAL);

        let mut ds = $mod_name::Dsp::new();
        ds.init(48_000.0);
        ds.apply_sliders();
        let mut max_b = 0.0_f64;
        let mut max_s = 0.0_f64;
        let mut out_s = [0.0_f64; 2];
        for i in 0..TOTAL {{
            if i == MID {{
                ds.set_param(0, p0_new);
                ds.apply_sliders();
            }}
            ds.process_sample(&[inputs[0][i], inputs[1][i]], &mut out_s);
            for ch in 0..2 {{
                let r = $ref_arr[ch][i];
                if $bit_exact {{
                    assert_eq!(out_b[ch][i].to_bits(), r.to_bits(), "{{}} block mismatch ch={{ch}} i={{i}}", $label);
                    assert_eq!(out_s[ch].to_bits(), r.to_bits(), "{{}} sample mismatch ch={{ch}} i={{i}}", $label);
                }}
                max_b = max_b.max((out_b[ch][i] - r).abs());
                max_s = max_s.max((out_s[ch] - r).abs());
            }}
        }}
        assert!(max_b <= $tol, "{{}} block max_err = {{max_b:e}} > {{:e}}", $label, $tol);
        assert!(max_s <= $tol, "{{}} sample max_err = {{max_s:e}} > {{:e}}", $label, $tol);
    }}}};
}}

fn main() {{
    verify_against_interp!("fx03_opt", fx03_opt, REF_FX03, 0.0_f64, true);
    verify_against_interp!("fx03_fast", fx03_fast, REF_FX03, 1e-12_f64, false);
    verify_against_interp!("quad_opt", quad_opt, REF_QUAD, 0.0_f64, true);
    verify_against_interp!("quad_fast", quad_fast, REF_QUAD, 1e-12_f64, false);
    verify_against_interp!("poly8_fast", poly8_fast, REF_POLY8, 1e-12_f64, false);
}}
"#
    );

    compile_and_run_rustc(
        "pass3_faithful_trig_interp_parity",
        &[
            ("fx03_opt.rs", &fx03_opt.rust),
            ("fx03_fast.rs", &fx03_fast.rust),
            ("quad_opt.rs", &quad_opt.rust),
            ("quad_fast.rs", &quad_fast.rust),
            ("poly8_fast.rs", &poly8_fast.rust),
        ],
        &main_src,
    );
}

// ---------------------------------------------------------------------------
// Pass 3d: Automatic Lookahead-4 Block-State-Space BiQuad Detection & Lowering
// ---------------------------------------------------------------------------

const SRC_BQ_DF2T_MONO: &str = r#"
import { bus, createPlugin, feedback, host, useDsp, useParam, z1 } from "gedk/std";

function BiquadDf2tMono() {
  const freq = useParam({ id: "freq", name: "Freq", default: 1200, min: 40, max: 14000, scale: "log" });
  const q = useParam({ id: "q", name: "Q", default: 1.4, min: 0.3, max: 8.0, step: 0.01 });
  useDsp(
    (input: SignalBus<2>, p: { freq: Signal; q: Signal }): SignalBus<2> => {
      const w0 = (2 * Math.PI * Math.min(Math.max(p.freq, 20), 18000)) / host.sampleRate;
      const cw = Math.cos(w0);
      const sw = Math.sin(w0);
      const alpha = sw / (2 * Math.max(p.q, 0.1));
      const invA0 = 1 / (1 + alpha);
      const b0 = ((1 - cw) * 0.5) * invA0;
      const b1 = (1 - cw) * invA0;
      const b2 = b0;
      const a1 = (-2 * cw) * invA0;
      const a2 = (1 - alpha) * invA0;

      const x = input[0];
      const st = feedback((s: SignalBus<2>): SignalBus<2> => {
        const y = b0 * x + s[0];
        const s1n = b1 * x - a1 * y + s[1];
        const s2n = b2 * x - a2 * y;
        return bus(s1n, s2n);
      });
      const y = b0 * x + z1(st[0]);
      return bus(y, y);
    },
    { freq, q },
  );
  return null;
}

export default createPlugin(BiquadDf2tMono, {
  name: "Biquad DF2T Mono",
  inputs: ["L", "R"],
  outputs: ["L", "R"],
});
"#;

const SRC_BQ_DF2T_STEREO: &str = r#"
import { bus, createPlugin, feedback, host, useDsp, useParam, z1 } from "gedk/std";

function biquadDf2t(x: Signal, freq: Signal, q: Signal): Signal {
  const w0 = (2 * Math.PI * Math.min(Math.max(freq, 20), 18000)) / host.sampleRate;
  const cw = Math.cos(w0);
  const sw = Math.sin(w0);
  const alpha = sw / (2 * Math.max(q, 0.1));
  const invA0 = 1 / (1 + alpha);
  const b0 = ((1 - cw) * 0.5) * invA0;
  const b1 = (1 - cw) * invA0;
  const b2 = b0;
  const a1 = (-2 * cw) * invA0;
  const a2 = (1 - alpha) * invA0;
  const st = feedback((s: SignalBus<2>): SignalBus<2> => {
    const y = b0 * x + s[0];
    return bus(b1 * x - a1 * y + s[1], b2 * x - a2 * y);
  });
  return b0 * x + z1(st[0]);
}

function BiquadDf2tStereo() {
  const freq = useParam({ id: "freq", name: "Freq", default: 1400, min: 40, max: 14000, scale: "log" });
  const q = useParam({ id: "q", name: "Q", default: 1.8, min: 0.3, max: 8.0, step: 0.01 });
  useDsp(
    (input: SignalBus<2>, p: { freq: Signal; q: Signal }): SignalBus<2> => {
      const yL = biquadDf2t(input[0], p.freq, p.q);
      const yR = biquadDf2t(input[1], p.freq * 1.15, p.q * 0.9);
      return bus(yL, yR);
    },
    { freq, q },
  );
  return null;
}

export default createPlugin(BiquadDf2tStereo, {
  name: "Biquad DF2T Stereo",
  inputs: ["L", "R"],
  outputs: ["L", "R"],
});
"#;

const SRC_BQ_DF2T_3LANE: &str = r#"
import { bus, createPlugin, feedback, host, useDsp, useParam } from "gedk/std";

function biquad3Lane(x: Signal, freq: Signal, q: Signal): Signal {
  const w0 = (2 * Math.PI * Math.min(Math.max(freq, 20), 18000)) / host.sampleRate;
  const cw = Math.cos(w0);
  const sw = Math.sin(w0);
  const alpha = sw / (2 * Math.max(q, 0.1));
  const invA0 = 1 / (1 + alpha);
  const b0 = ((1 - cw) * 0.5) * invA0;
  const b1 = (1 - cw) * invA0;
  const b2 = b0;
  const a1 = (-2 * cw) * invA0;
  const a2 = (1 - alpha) * invA0;
  const st = feedback((s: SignalBus<3>): SignalBus<3> => {
    const y = b0 * x + s[1];
    return bus(y, b1 * x - a1 * y + s[2], b2 * x - a2 * y);
  });
  return st[0];
}

function BiquadDf2t3Lane() {
  const freq = useParam({ id: "freq", name: "Freq", default: 950, min: 40, max: 14000, scale: "log" });
  const q = useParam({ id: "q", name: "Q", default: 1.2, min: 0.3, max: 8.0, step: 0.01 });
  useDsp(
    (input: SignalBus<2>, p: { freq: Signal; q: Signal }): SignalBus<2> => {
      return bus(biquad3Lane(input[0], p.freq, p.q), biquad3Lane(input[1], p.freq * 1.1, p.q));
    },
    { freq, q },
  );
  return null;
}

export default createPlugin(BiquadDf2t3Lane, {
  name: "Biquad DF2T 3-Lane",
  inputs: ["L", "R"],
  outputs: ["L", "R"],
});
"#;

const SRC_BQ_DF1_STEREO: &str = r#"
import { bus, createPlugin, feedback, host, useDsp, useParam, z1 } from "gedk/std";

function biquadDf1(x: Signal, freq: Signal, q: Signal): Signal {
  const w0 = (2 * Math.PI * Math.min(Math.max(freq, 20), 18000)) / host.sampleRate;
  const cw = Math.cos(w0);
  const sw = Math.sin(w0);
  const alpha = sw / (2 * Math.max(q, 0.1));
  const invA0 = 1 / (1 + alpha);
  const b0 = ((1 - cw) * 0.5) * invA0;
  const b1 = (1 - cw) * invA0;
  const b2 = b0;
  const a1 = (-2 * cw) * invA0;
  const a2 = (1 - alpha) * invA0;
  const x1 = z1(x);
  const x2 = z1(x1);
  const fir = b0 * x + b1 * x1 + b2 * x2;
  const st = feedback((s: SignalBus<2>): SignalBus<2> => {
    const y = fir - a1 * s[0] - a2 * s[1];
    return bus(y, s[0]);
  });
  return st[0];
}

function BiquadDf1Stereo() {
  const freq = useParam({ id: "freq", name: "Freq", default: 1600, min: 40, max: 14000, scale: "log" });
  const q = useParam({ id: "q", name: "Q", default: 1.5, min: 0.3, max: 8.0, step: 0.01 });
  useDsp(
    (input: SignalBus<2>, p: { freq: Signal; q: Signal }): SignalBus<2> => {
      return bus(biquadDf1(input[0], p.freq, p.q), biquadDf1(input[1], p.freq * 0.85, p.q));
    },
    { freq, q },
  );
  return null;
}

export default createPlugin(BiquadDf1Stereo, {
  name: "Biquad DF1 Stereo",
  inputs: ["L", "R"],
  outputs: ["L", "R"],
});
"#;

const SRC_EQ3_SERIAL_DF2T: &str = r#"
import { bus, createPlugin, feedback, host, useDsp, useParam, z1 } from "gedk/std";

function peakingBand(x: Signal, freq: Signal, q: Signal, gainDb: Signal): Signal {
  const a = Math.pow(10, gainDb / 40);
  const w0 = (2 * Math.PI * Math.min(Math.max(freq, 20), 18000)) / host.sampleRate;
  const cw = Math.cos(w0);
  const sw = Math.sin(w0);
  const alpha = sw / (2 * Math.max(q, 0.1));
  const invA0 = 1 / (1 + alpha / a);
  const b0 = (1 + alpha * a) * invA0;
  const b1 = (-2 * cw) * invA0;
  const b2 = (1 - alpha * a) * invA0;
  const a1 = b1;
  const a2 = (1 - alpha / a) * invA0;
  const st = feedback((s: SignalBus<2>): SignalBus<2> => {
    const y = b0 * x + s[0];
    return bus(b1 * x - a1 * y + s[1], b2 * x - a2 * y);
  });
  return b0 * x + z1(st[0]);
}

function Eq3SerialDf2t() {
  const f1 = useParam({ id: "f1", name: "Low Freq", default: 240, min: 40, max: 1000, scale: "log" });
  const g1 = useParam({ id: "g1", name: "Low Gain", default: 4.5, min: -12, max: 12, step: 0.1 });
  const g2 = useParam({ id: "g2", name: "Mid Gain", default: -3.5, min: -12, max: 12, step: 0.1 });
  const g3 = useParam({ id: "g3", name: "High Gain", default: 3.0, min: -12, max: 12, step: 0.1 });
  useDsp(
    (input: SignalBus<2>, p: { f1: Signal; g1: Signal; g2: Signal; g3: Signal }): SignalBus<2> => {
      const y1 = peakingBand(input[0], p.f1, 1.1, p.g1);
      const y2 = peakingBand(y1, 1350, 1.6, p.g2);
      const y3 = peakingBand(y2, 5200, 1.2, p.g3);
      return bus(y3, y3);
    },
    { f1, g1, g2, g3 },
  );
  return null;
}

export default createPlugin(Eq3SerialDf2t, {
  name: "EQ3 Serial DF2T",
  inputs: ["L", "R"],
  outputs: ["L", "R"],
});
"#;

const SRC_BQ_METERED_STAGE: &str = r#"
import { bus, createPlugin, feedback, host, useDsp, useParam, z1 } from "gedk/std";

function MeteredBiquad() {
  const freq = useParam({ id: "freq", name: "Freq", default: 1100, min: 40, max: 14000, scale: "log" });
  useDsp(
    (input: SignalBus<2>, p: { freq: Signal }) => {
      const w0 = (2 * Math.PI * Math.min(Math.max(p.freq, 20), 18000)) / host.sampleRate;
      const cw = Math.cos(w0);
      const sw = Math.sin(w0);
      const alpha = sw / 2.4;
      const invA0 = 1 / (1 + alpha);
      const b0 = ((1 - cw) * 0.5) * invA0;
      const b1 = (1 - cw) * invA0;
      const b2 = b0;
      const a1 = (-2 * cw) * invA0;
      const a2 = (1 - alpha) * invA0;
      const st = feedback((s: SignalBus<2>): SignalBus<2> => {
        const y = b0 * input[0] + s[0];
        return bus(b1 * input[0] - a1 * y + s[1], b2 * input[0] - a2 * y);
      });
      const y = b0 * input[0] + z1(st[0]);
      return { output: bus(y, y), report: { gainReductionDb: y } };
    },
    { freq },
  );
  return null;
}

export default createPlugin(MeteredBiquad, {
  name: "Metered Biquad",
  inputs: ["L", "R"],
  outputs: ["L", "R"],
});
"#;

const SRC_SVF_DUAL_OUT: &str = r#"
import { bus, createPlugin, feedback, host, useDsp, useParam } from "gedk/std";

function SvfDualOut() {
  const cutoff = useParam({ id: "cutoff", name: "Cutoff", default: 1100, min: 60, max: 12000, scale: "log" });
  const res = useParam({ id: "res", name: "Res", default: 0.45, min: 0.1, max: 2.0, step: 0.01 });
  useDsp(
    (input: SignalBus<2>, p: { cutoff: Signal; res: Signal }): SignalBus<2> => {
      const g = Math.tan(Math.min(Math.max((Math.PI * p.cutoff) / host.sampleRate, 0.001), 1.2));
      const a1 = 1 / (1 + g * (g + p.res));
      const a2 = g * a1;
      const a3 = g * a2;
      const x = input[0];
      const state = feedback((ic: SignalBus<2>): SignalBus<2> => {
        const v3 = x - ic[1];
        const v1 = a1 * ic[0] + a2 * v3;
        const v2 = ic[1] + a2 * ic[0] + a3 * v3;
        return bus(2 * v1 - ic[0], 2 * v2 - ic[1]);
      });
      const v3o = x - state[1];
      const bp = a1 * state[0] + a2 * v3o;
      const lp = state[1] + a2 * state[0] + a3 * v3o;
      return bus(lp, bp);
    },
    { cutoff, res },
  );
  return null;
}

export default createPlugin(SvfDualOut, {
  name: "SVF Dual Out",
  inputs: ["L", "R"],
  outputs: ["L", "R"],
});
"#;

#[test]
fn pass3d_fast_math_lookahead_biquad_detection_codegen_and_interp_parity() {
    // 1) Verify standalone prelude compiles with ZERO warnings under `-C target-cpu=native -D dead_code`.
    let mut prelude_single = String::new();
    emit_lookahead_bq_prelude(true, false, &mut prelude_single);
    assert!(prelude_single.contains("fn gedk_biquad_ss_la4_f64("));
    assert!(!prelude_single.contains("fn gedk_biquad_ss_la4_2out_f64("));

    let mut prelude_both = String::new();
    emit_lookahead_bq_prelude(true, true, &mut prelude_both);
    let prelude_check_main = format!(
        "#![deny(dead_code)]\n{prelude_both}\nfn main() {{\n\
         let c1 = gedk_biquad_ss_la4_coeffs(0.5, 1.0, -0.25, 0.0, 0.2, 0.1, 1.0, 0.0, 0.3);\n\
         let mut st1 = [0.0_f64; 2];\n\
         let inp = [1.0_f64; 13];\n\
         let mut out1 = [0.0_f64; 13];\n\
         gedk_biquad_ss_la4_f64(&c1, &mut st1, &inp, &mut out1);\n\
         let c2 = gedk_biquad_ss_la4_2out_coeffs(0.5, 1.0, -0.25, 0.0, 0.2, 0.1, 1.0, 0.0, 0.3, 0.0, 1.0, 0.0);\n\
         let mut st2 = [0.0_f64; 2];\n\
         let mut oa = [0.0_f64; 13];\n\
         let mut ob = [0.0_f64; 13];\n\
         gedk_biquad_ss_la4_2out_f64(&c2, &mut st2, &inp, &mut oa, &mut ob);\n\
         assert!((out1[12] - oa[12]).abs() < 1e-14);\n\
         }}\n"
    );
    {
        let dir = fresh_temp_dir("pass3d_prelude_dead_code");
        let main_path = dir.join("main.rs");
        let bin_path = dir.join("runner");
        fs::write(&main_path, prelude_check_main).expect("write prelude test");
        let output = Command::new("rustc")
            .arg("-C")
            .arg("opt-level=3")
            .arg("-C")
            .arg("target-cpu=native")
            .arg("-D")
            .arg("dead_code")
            .arg(&main_path)
            .arg("-o")
            .arg(&bin_path)
            .output()
            .expect("invoke rustc");
        assert!(
            output.status.success(),
            "lookahead_bq prelude failed -C target-cpu=native -D dead_code:\n{}",
            String::from_utf8_lossy(&output.stderr)
        );
        let run = Command::new(&bin_path).output().expect("run prelude test");
        let _ = fs::remove_dir_all(&dir);
        assert!(run.status.success());
    }

    // 2) Negative check: nonlinear 2-state recurrence MUST NOT match LookaheadBq!
    {
        let src_nonlin = r#"
import { bus, createPlugin, feedback, useDsp } from "gedk/std";
function Nonlin2State() {
  useDsp((input: SignalBus<2>): SignalBus<2> => {
    const st = feedback((s: SignalBus<2>): SignalBus<2> => {
      const y = Math.sin(s[0]) * 0.5 + input[0];
      return bus(y + 0.25 * s[1], -0.2 * y);
    });
    return bus(st[0], st[1]);
  });
  return null;
}
export default createPlugin(Nonlin2State, { name: "Nonlin2State", inputs: ["L", "R"], outputs: ["L", "R"] });
"#;
        let checked = check_program_from_source("nonlin_2state.gedk", src_nonlin).expect("check");
        let prog = checked.program();
        let fp = prog.functional.as_ref().unwrap();
        let mut diags = Vec::new();
        let fast_cg = opt::compile_fast_math(&fp.raw, prog, 32, &mut diags).expect("fast_math");
        assert_eq!(
            fast_cg.summary.lookahead_biquads, 0,
            "nonlinear 2-state recurrence must NOT trigger lookahead_biquads"
        );
        assert!(fast_cg.lookahead_bq.is_none());
    }

    // 3) Check detection counts, selective codegen, `-C target-cpu=native -D dead_code` build,
    //    and tight numerical parity (< 1e-12) against GraphInterpreter across all 7 variants!
    struct Case {
        name: &'static str,
        src: &'static str,
        expected_biquads: usize,
        expect_whole_block: bool,
        expect_dual_helper: bool,
    }
    let cases = [
        Case {
            name: "df2t_mono",
            src: SRC_BQ_DF2T_MONO,
            expected_biquads: 1,
            expect_whole_block: true,
            expect_dual_helper: false,
        },
        Case {
            name: "df2t_stereo",
            src: SRC_BQ_DF2T_STEREO,
            expected_biquads: 2,
            expect_whole_block: true,
            expect_dual_helper: false,
        },
        Case {
            name: "df2t_3lane",
            src: SRC_BQ_DF2T_3LANE,
            expected_biquads: 2,
            expect_whole_block: true,
            expect_dual_helper: false,
        },
        Case {
            name: "df1_stereo",
            src: SRC_BQ_DF1_STEREO,
            expected_biquads: 2,
            expect_whole_block: false,
            expect_dual_helper: false,
        },
        Case {
            name: "eq3_serial",
            src: SRC_EQ3_SERIAL_DF2T,
            expected_biquads: 3,
            expect_whole_block: false,
            expect_dual_helper: false,
        },
        Case {
            name: "metered_bq",
            src: SRC_BQ_METERED_STAGE,
            expected_biquads: 1,
            expect_whole_block: false,
            expect_dual_helper: false,
        },
        Case {
            name: "svf_dual",
            src: SRC_SVF_DUAL_OUT,
            expected_biquads: 1,
            expect_whole_block: true,
            expect_dual_helper: true,
        },
    ];

    const TOTAL: usize = 590;
    const MID: usize = 334;
    let gen_input = |ch: usize, i: usize| -> f64 {
        let t = i as f64;
        let p = (ch as f64 + 1.0) * 0.31;
        0.5 * f64::sin(t * 0.067 * (ch as f64 + 1.0) + p)
            + 0.25 * f64::cos(t * 0.191 - p)
            + 0.1 * f64::sin(t * 0.431 + 0.7 * p)
    };
    let inputs: Vec<Vec<f64>> = (0..2)
        .map(|ch| (0..TOTAL).map(|i| gen_input(ch, i)).collect())
        .collect();

    let mut files: Vec<(String, String)> = Vec::new();
    let mut ref_consts = String::new();

    for c in &cases {
        let checked = check_program_from_source(&format!("{}.gedk", c.name), c.src).expect("check");
        let prog = checked.program();
        let fp = prog.functional.as_ref().unwrap();
        let opt_cg = fp.compiled_default.as_ref().unwrap();
        assert_eq!(
            opt_cg.summary.lookahead_biquads, 0,
            "{}: Optimized mode must have lookahead_biquads == 0",
            c.name
        );

        let mut diags = Vec::new();
        let fast_cg = opt::compile_fast_math(&fp.raw, prog, 32, &mut diags)
            .expect("compile_fast_math must succeed");
        assert_eq!(
            fast_cg.summary.lookahead_biquads, c.expected_biquads,
            "{}: unexpected lookahead_biquads count",
            c.name
        );
        assert_eq!(
            fast_cg.lookahead_bq.is_some(),
            c.expect_whole_block,
            "{}: unexpected whole-block lookahead_bq status",
            c.name
        );
        if c.name == "eq3_serial" {
            let cs = fast_cg.chunk_schedule.as_ref().unwrap();
            let lbq_stages = cs
                .stages
                .iter()
                .filter(|st| matches!(st, LoopStage::LookaheadBq { .. }))
                .count();
            let stateless_stages = cs
                .stages
                .iter()
                .filter(|st| matches!(st, LoopStage::StatelessChunk { .. }))
                .count();
            assert_eq!(lbq_stages, 3, "eq3_serial should have 3 LookaheadBq stages");
            assert_eq!(
                stateless_stages, 0,
                "eq3_serial dead pre-multiply StatelessChunk stages should be pruned"
            );
        }

        let opt_dsp = checked
            .emit_native_dsp(&opts_with_mode(FunctionalOptMode::Optimized))
            .expect("emit opt");
        let fast_dsp = checked
            .emit_native_dsp(&opts_with_mode(FunctionalOptMode::FastMath))
            .expect("emit fast");

        assert!(
            !opt_dsp.rust.contains("gedk_biquad_ss_la4_"),
            "{}: Optimized mode must NOT emit Lookahead-4 biquad helpers",
            c.name
        );
        if c.expect_dual_helper {
            assert!(
                fast_dsp.rust.contains("fn gedk_biquad_ss_la4_2out_f64(")
                    && !fast_dsp.rust.contains("fn gedk_biquad_ss_la4_f64("),
                "{}: expected ONLY dual helper in FastMath",
                c.name
            );
        } else {
            assert!(
                fast_dsp.rust.contains("fn gedk_biquad_ss_la4_f64(")
                    && !fast_dsp.rust.contains("fn gedk_biquad_ss_la4_2out_f64("),
                "{}: expected ONLY single helper in FastMath",
                c.name
            );
        }

        files.push((format!("{}_opt.rs", c.name), opt_dsp.rust));
        files.push((format!("{}_fast.rs", c.name), fast_dsp.rust));

        // Ground-truth GraphInterpreter run with mid-stream param 0 change at MID.
        let mut interp =
            GraphInterpreter::from_checked(&checked, &NativeDspOptions::default()).expect("interp");
        interp.init(48_000.0);
        interp.apply_sliders();
        let mut ref_out = vec![vec![0.0_f64; TOTAL]; 2];
        let mut out_f = [0.0_f64; 2];
        for i in 0..TOTAL {
            if i == MID {
                let p0_new = interp.get_param(0) * 1.45;
                interp.set_param(0, p0_new);
                interp.apply_sliders();
            }
            interp.process_sample(&[inputs[0][i], inputs[1][i]], &mut out_f);
            ref_out[0][i] = out_f[0];
            ref_out[1][i] = out_f[1];
        }

        let const_name = format!("REF_{}", c.name.to_uppercase());
        ref_consts.push_str(&format!("const {const_name}: [[f64; {TOTAL}]; 2] = [\n"));
        for ch in &ref_out {
            ref_consts.push_str("    [");
            for (idx, &v) in ch.iter().enumerate() {
                if idx > 0 {
                    ref_consts.push_str(", ");
                }
                ref_consts.push_str(&format!("f64::from_bits(0x{:016x}_u64)", v.to_bits()));
            }
            ref_consts.push_str("],\n");
        }
        ref_consts.push_str("];\n");
    }

    let mut main_src = String::new();
    for c in &cases {
        main_src.push_str(&format!("mod {}_opt;\nmod {}_fast;\n", c.name, c.name));
    }
    main_src.push_str(&ref_consts);
    main_src.push_str(&format!(
        r#"
fn gen_input(ch: usize, i: usize) -> f64 {{
    let t = i as f64;
    let p = (ch as f64 + 1.0) * 0.31;
    0.5 * f64::sin(t * 0.067 * (ch as f64 + 1.0) + p)
        + 0.25 * f64::cos(t * 0.191 - p)
        + 0.1 * f64::sin(t * 0.431 + 0.7 * p)
}}

macro_rules! verify_bq {{
    ($label:expr, $opt_mod:ident, $fast_mod:ident, $ref_arr:expr) => {{{{
        const TOTAL: usize = {TOTAL};
        const MID: usize = {MID};
        let inputs: Vec<Vec<f64>> = (0..2)
            .map(|ch| (0..TOTAL).map(|i| gen_input(ch, i)).collect())
            .collect();

        let mut o = $opt_mod::Dsp::new();
        let mut f = $fast_mod::Dsp::new();
        o.init(48_000.0);
        f.init(48_000.0);
        o.apply_sliders();
        f.apply_sliders();

        let mut out_o = vec![vec![0.0_f64; TOTAL]; 2];
        let mut out_f = vec![vec![0.0_f64; TOTAL]; 2];

        // Non-multiple-of-4 splits: 1, 3, 7, 64, 128, 131 (= 334 == MID), then param update, then 256 (= 590 == TOTAL)
        let splits_a = [1usize, 3, 7, 64, 128, 131];
        let mut pos = 0usize;
        for &sz in &splits_a {{
            let ir: [&[f64]; 2] = [&inputs[0][pos..pos + sz], &inputs[1][pos..pos + sz]];
            let (oo0, oo1) = out_o.split_at_mut(1);
            let mut oro: [&mut [f64]; 2] = [&mut oo0[0][pos..pos + sz], &mut oo1[0][pos..pos + sz]];
            let (of0, of1) = out_f.split_at_mut(1);
            let mut orf: [&mut [f64]; 2] = [&mut of0[0][pos..pos + sz], &mut of1[0][pos..pos + sz]];
            o.process_block(&ir, &mut oro, sz);
            f.process_block(&ir, &mut orf, sz);
            pos += sz;
        }}
        assert_eq!(pos, MID);

        // Parameter change between blocks!
        let p0_new = o.get_param(0) * 1.45;
        o.set_param(0, p0_new);
        f.set_param(0, p0_new);
        o.apply_sliders();
        f.apply_sliders();

        let splits_b = [256usize];
        for &sz in &splits_b {{
            let ir: [&[f64]; 2] = [&inputs[0][pos..pos + sz], &inputs[1][pos..pos + sz]];
            let (oo0, oo1) = out_o.split_at_mut(1);
            let mut oro: [&mut [f64]; 2] = [&mut oo0[0][pos..pos + sz], &mut oo1[0][pos..pos + sz]];
            let (of0, of1) = out_f.split_at_mut(1);
            let mut orf: [&mut [f64]; 2] = [&mut of0[0][pos..pos + sz], &mut of1[0][pos..pos + sz]];
            o.process_block(&ir, &mut oro, sz);
            f.process_block(&ir, &mut orf, sz);
            pos += sz;
        }}
        assert_eq!(pos, TOTAL);

        // Check FastMath process_sample continuity too!
        let mut fs = $fast_mod::Dsp::new();
        fs.init(48_000.0);
        fs.apply_sliders();
        let mut out_fs = [0.0_f64; 2];

        let mut max_err_block = 0.0_f64;
        let mut max_err_sample = 0.0_f64;
        for i in 0..TOTAL {{
            if i == MID {{
                fs.set_param(0, p0_new);
                fs.apply_sliders();
            }}
            fs.process_sample(&[inputs[0][i], inputs[1][i]], &mut out_fs);
            for ch in 0..2 {{
                let r = $ref_arr[ch][i];
                assert_eq!(
                    out_o[ch][i].to_bits(),
                    r.to_bits(),
                    "{{}} Optimized ch={{ch}} i={{i}} not 0-ULP vs GraphInterpreter",
                    $label
                );
                max_err_block = max_err_block.max((out_f[ch][i] - r).abs());
                max_err_sample = max_err_sample.max((out_fs[ch] - r).abs());
            }}
        }}
        assert!(
            max_err_block < 1e-12,
            "{{}}: FastMath block max_err = {{max_err_block:e}} >= 1e-12",
            $label
        );
        assert!(
            max_err_sample < 1e-12,
            "{{}}: FastMath sample max_err = {{max_err_sample:e}} >= 1e-12",
            $label
        );
        println!("{{}}: block_max_err={{:.3e}} sample_max_err={{:.3e}}", $label, max_err_block, max_err_sample);
    }}}};
}}

fn main() {{
    verify_bq!("df2t_mono", df2t_mono_opt, df2t_mono_fast, REF_DF2T_MONO);
    verify_bq!("df2t_stereo", df2t_stereo_opt, df2t_stereo_fast, REF_DF2T_STEREO);
    verify_bq!("df2t_3lane", df2t_3lane_opt, df2t_3lane_fast, REF_DF2T_3LANE);
    verify_bq!("df1_stereo", df1_stereo_opt, df1_stereo_fast, REF_DF1_STEREO);
    verify_bq!("eq3_serial", eq3_serial_opt, eq3_serial_fast, REF_EQ3_SERIAL);
    verify_bq!("metered_bq", metered_bq_opt, metered_bq_fast, REF_METERED_BQ);
    verify_bq!("svf_dual", svf_dual_opt, svf_dual_fast, REF_SVF_DUAL);
}}
"#
    ));

    // Compile with `-C opt-level=3 -C target-cpu=native`!
    // (Standalone zero-dead-code verification under `-C target-cpu=native -D dead_code` already ran above.)
    let dir = fresh_temp_dir("pass3d_lookahead_bq_parity");
    for (name, content) in &files {
        fs::write(dir.join(name), content).expect("write generated dsp");
    }
    let main_path = dir.join("main.rs");
    let bin_path = dir.join("runner");
    fs::write(&main_path, &main_src).expect("write runner main.rs");
    let output = Command::new("rustc")
        .arg("-C")
        .arg("opt-level=3")
        .arg("-C")
        .arg("target-cpu=native")
        .arg("-A")
        .arg("warnings")
        .arg(&main_path)
        .arg("-o")
        .arg(&bin_path)
        .output()
        .expect("invoke rustc");
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        let _ = fs::remove_dir_all(&dir);
        panic!("rustc -C target-cpu=native failed for pass3d:\n{stderr}");
    }
    let run = Command::new(&bin_path).output().expect("run parity binary");
    let stdout = String::from_utf8_lossy(&run.stdout).into_owned();
    let stderr = String::from_utf8_lossy(&run.stderr).into_owned();
    let _ = fs::remove_dir_all(&dir);
    assert!(
        run.status.success(),
        "pass3d parity runner failed:\nstdout:\n{stdout}\nstderr:\n{stderr}"
    );
    eprintln!("[pass3d parity]\n{stdout}");
}

#[test]
fn pass3d_fast_math_lookahead_biquad_benchmark_core0() {
    let mono_opt = compile_native_rust_dsp_from_source(
        "df2t_mono.gedk",
        SRC_BQ_DF2T_MONO,
        &opts_with_mode(FunctionalOptMode::Optimized),
    )
    .expect("emit mono opt");
    let mono_fast = compile_native_rust_dsp_from_source(
        "df2t_mono.gedk",
        SRC_BQ_DF2T_MONO,
        &opts_with_mode(FunctionalOptMode::FastMath),
    )
    .expect("emit mono fast");
    let stereo_opt = compile_native_rust_dsp_from_source(
        "df2t_stereo.gedk",
        SRC_BQ_DF2T_STEREO,
        &opts_with_mode(FunctionalOptMode::Optimized),
    )
    .expect("emit stereo opt");
    let stereo_fast = compile_native_rust_dsp_from_source(
        "df2t_stereo.gedk",
        SRC_BQ_DF2T_STEREO,
        &opts_with_mode(FunctionalOptMode::FastMath),
    )
    .expect("emit stereo fast");
    let eq3_opt = compile_native_rust_dsp_from_source(
        "eq3_serial.gedk",
        SRC_EQ3_SERIAL_DF2T,
        &opts_with_mode(FunctionalOptMode::Optimized),
    )
    .expect("emit eq3 opt");
    let eq3_fast = compile_native_rust_dsp_from_source(
        "eq3_serial.gedk",
        SRC_EQ3_SERIAL_DF2T,
        &opts_with_mode(FunctionalOptMode::FastMath),
    )
    .expect("emit eq3 fast");

    let main_src = r#"
use std::hint::black_box;
use std::time::Instant;

mod mono_opt;
mod mono_fast;
mod stereo_opt;
mod stereo_fast;
mod eq3_opt;
mod eq3_fast;

macro_rules! bench_pair {
    ($label:expr, $opt_mod:ident, $fast_mod:ident) => {{
        const BLOCK: usize = 256;
        const WARMUP: usize = 500;
        const ITERS: usize = 8_000;
        let in0: Vec<f64> = (0..BLOCK).map(|i| 0.4 * ((i as f64) * 0.05).sin()).collect();
        let in1: Vec<f64> = (0..BLOCK).map(|i| 0.4 * ((i as f64) * 0.07).cos()).collect();
        let ir: [&[f64]; 2] = [&in0, &in1];
        let mut out0 = vec![0.0_f64; BLOCK];
        let mut out1 = vec![0.0_f64; BLOCK];

        let mut d_opt = $opt_mod::Dsp::new();
        d_opt.init(48_000.0);
        d_opt.apply_sliders();
        for _ in 0..WARMUP {
            let mut or: [&mut [f64]; 2] = [&mut out0, &mut out1];
            d_opt.process_block(black_box(&ir), &mut or, BLOCK);
        }
        let t0 = Instant::now();
        for _ in 0..ITERS {
            let mut or: [&mut [f64]; 2] = [&mut out0, &mut out1];
            d_opt.process_block(black_box(&ir), &mut or, BLOCK);
            black_box(or[0][0]);
        }
        let dt_opt = t0.elapsed().as_nanos() as f64 / ((ITERS * BLOCK) as f64);

        let mut d_fast = $fast_mod::Dsp::new();
        d_fast.init(48_000.0);
        d_fast.apply_sliders();
        for _ in 0..WARMUP {
            let mut or: [&mut [f64]; 2] = [&mut out0, &mut out1];
            d_fast.process_block(black_box(&ir), &mut or, BLOCK);
        }
        let t1 = Instant::now();
        for _ in 0..ITERS {
            let mut or: [&mut [f64]; 2] = [&mut out0, &mut out1];
            d_fast.process_block(black_box(&ir), &mut or, BLOCK);
            black_box(or[0][0]);
        }
        let dt_fast = t1.elapsed().as_nanos() as f64 / ((ITERS * BLOCK) as f64);

        println!(
            "{:<14} Optimized: {:6.3} ns/frame | FastMath: {:6.3} ns/frame | Speedup: {:.2}x",
            $label,
            dt_opt,
            dt_fast,
            dt_opt / dt_fast
        );
    }};
}

fn main() {
    bench_pair!("df2t_mono", mono_opt, mono_fast);
    bench_pair!("df2t_stereo", stereo_opt, stereo_fast);
    bench_pair!("eq3_serial", eq3_opt, eq3_fast);
}
"#;

    let dir = fresh_temp_dir("pass3d_lookahead_bq_bench");
    for (name, content) in [
        ("mono_opt.rs", &mono_opt.rust),
        ("mono_fast.rs", &mono_fast.rust),
        ("stereo_opt.rs", &stereo_opt.rust),
        ("stereo_fast.rs", &stereo_fast.rust),
        ("eq3_opt.rs", &eq3_opt.rust),
        ("eq3_fast.rs", &eq3_fast.rust),
    ] {
        fs::write(dir.join(name), content).expect("write bench dsp");
    }
    let main_path = dir.join("main.rs");
    let bin_path = dir.join("bench_runner");
    fs::write(&main_path, main_src).expect("write bench main.rs");

    let output = Command::new("rustc")
        .arg("-C")
        .arg("opt-level=3")
        .arg("-C")
        .arg("target-cpu=native")
        .arg("-A")
        .arg("warnings")
        .arg(&main_path)
        .arg("-o")
        .arg(&bin_path)
        .output()
        .expect("invoke rustc");
    assert!(
        output.status.success(),
        "bench rustc failed:\n{}",
        String::from_utf8_lossy(&output.stderr)
    );

    let run = Command::new("taskset")
        .arg("-c")
        .arg("0")
        .arg(&bin_path)
        .output()
        .or_else(|_| Command::new(&bin_path).output())
        .expect("run bench binary");
    let stdout = String::from_utf8_lossy(&run.stdout).into_owned();
    let stderr = String::from_utf8_lossy(&run.stderr).into_owned();
    let _ = fs::remove_dir_all(&dir);
    assert!(
        run.status.success(),
        "bench runner failed:\nstdout:\n{stdout}\nstderr:\n{stderr}"
    );
    eprintln!("[pass3d core-0 benchmark]\n{stdout}");
}

#[test]
fn pass_f2_and_f3_direct_delay_decoupled_soa_and_delay_cut_scc_wrap_parity() {
    // Stereo fractional-delay Karplus-Strong waveguide with `in * 0.25` pre-stage
    // exercises Pass F2 (`gedk_soa_dd_direct_0` + fused Phase-2/3 ring writes across wrap-around).
    let src_ks = r#"
import { bus, createPlugin, delay, feedback, host, useDsp, useParam } from "gedk/std";

function padeTanh(x: Signal): Signal {
  const c = Math.min(Math.max(x, -3), 3);
  const c2 = c * c;
  return (c * (27 + c2)) / (27 + 9 * c2);
}

function stringVoice(x: Signal, freq: Signal, fb: Signal, bright: Signal): Signal {
  const period = Math.min(Math.max(host.sampleRate / freq - 1.5, 2), 1020);
  const i0 = Math.floor(period);
  const frac = period - i0;
  const invBright = 1 - bright;

  const st = feedback<2>((prev: SignalBus<2>): SignalBus<2> => {
    const yPrev = prev[0];
    const tapPrev = prev[1];
    const d0 = delay(yPrev, i0, 1023);
    const d1 = delay(yPrev, i0 + 1, 1023);
    const tap = d0 + (d1 - d0) * frac;
    const lp = bright * tap + invBright * tapPrev;
    const nextY = padeTanh(x * 0.25 + fb * lp);
    return bus(nextY, tap);
  });
  return st[0];
}

function KsWrap() {
  const freq = useParam({ id: "freq", name: "Freq", default: 220, min: 60, max: 2000 });
  const fb = useParam({ id: "fb", name: "Fb", default: 0.96, min: 0.5, max: 0.995 });
  const bright = useParam({ id: "bright", name: "Bright", default: 0.5, min: 0.0, max: 1.0 });
  useDsp(
    (input: SignalBus<2>, p: { freq: Signal; fb: Signal; bright: Signal }): SignalBus<2> =>
      bus(
        stringVoice(input[0], p.freq, p.fb, p.bright),
        stringVoice(input[1], p.freq * 1.005, p.fb, p.bright),
      ),
    { freq, fb, bright },
  );
  return null;
}

export default createPlugin(KsWrap, { name: "KsWrap", inputs: ["L", "R"], outputs: ["L", "R"] });
"#;

    let ks_unopt = compile_native_rust_dsp_from_source(
        "ks_wrap_unopt.gedk",
        src_ks,
        &opts_with_mode(FunctionalOptMode::Unoptimized),
    )
    .expect("emit ks unopt");
    let ks_opt = compile_native_rust_dsp_from_source(
        "ks_wrap_opt.gedk",
        src_ks,
        &opts_with_mode(FunctionalOptMode::Optimized),
    )
    .expect("emit ks opt");
    let ks_fast = compile_native_rust_dsp_from_source(
        "ks_wrap_fast.gedk",
        src_ks,
        &opts_with_mode(FunctionalOptMode::FastMath),
    )
    .expect("emit ks fast");

    assert!(
        ks_opt.rust.contains("gedk_soa_dd_direct_0(")
            && ks_fast.rust.contains("gedk_soa_dd_direct_0("),
        "Karplus-Strong waveguide must emit Pass F2 DirectDelayDecoupledSoaFastPath"
    );
    assert!(
        ks_opt.rust.contains("let dw_all: &mut [f64]")
            && ks_fast.rust.contains("let dw_all: &mut [f64]"),
        "Pass F2 must fuse Phase-3 ring writes directly into Phase 2 (zero memcpy)"
    );

    // Also confirm Pass F3 Contiguous Delay-Cut Direct Single-SCC + inline staggered rings on FDN.
    let fdn_opt = compile_native_rust_dsp_from_source(
        "fdn_f3_opt.gedk",
        SRC_05_SCHROEDER_FDN_REVERB,
        &opts_with_mode(FunctionalOptMode::Optimized),
    )
    .expect("emit fdn opt");
    let fdn_fast = compile_native_rust_dsp_from_source(
        "fdn_f3_fast.gedk",
        SRC_05_SCHROEDER_FDN_REVERB,
        &opts_with_mode(FunctionalOptMode::FastMath),
    )
    .expect("emit fdn fast");
    assert!(
        fdn_opt.rust.contains("let __m1 = __m - 1;")
            && fdn_fast.rust.contains("let __m1 = __m - 1;"),
        "FDN reverb must emit Pass F3 Contiguous Delay-Cut Direct Single-SCC"
    );
    assert!(
        fdn_fast.rust.contains("[f64; 258]") || fdn_fast.rust.contains("[f64; 514]"),
        "FDN reverb must use inline +16B-staggered ring arrays"
    );

    let main_src = r#"
mod ks_unopt;
mod ks_opt;
mod ks_fast;
mod fdn_opt;
mod fdn_fast;

fn main() {
    // Run >2500 frames across irregular splits so the 1024/2048 ring buffers wrap multiple times,
    // exercising both `w < mask` full vector chunks and `w == mask` single-sample wrap!
    const TOTAL: usize = 2600;
    let in0: Vec<f64> = (0..TOTAL).map(|i| if i < 64 { 0.8 * ((i as f64) * 0.37).sin() } else { 0.05 * ((i as f64) * 0.11).cos() }).collect();
    let in1: Vec<f64> = (0..TOTAL).map(|i| if i < 64 { 0.7 * ((i as f64) * 0.53).cos() } else { 0.05 * ((i as f64) * 0.17).sin() }).collect();
    let splits = [1usize, 7, 17, 31, 64, 65, 128, 255, 256, 512, 13, 64, 512, 675];

    let mut ku = ks_unopt::Dsp::new();
    let mut ko = ks_opt::Dsp::new();
    let mut kf = ks_fast::Dsp::new();
    ku.init(48_000.0); ko.init(48_000.0); kf.init(48_000.0);
    ku.apply_sliders(); ko.apply_sliders(); kf.apply_sliders();

    let mut ou = [vec![0.0; TOTAL], vec![0.0; TOTAL]];
    let mut oo = [vec![0.0; TOTAL], vec![0.0; TOTAL]];
    let mut of = [vec![0.0; TOTAL], vec![0.0; TOTAL]];
    let mut pos = 0usize;
    for &sz in &splits {
        let n = sz.min(TOTAL - pos);
        if n == 0 { break; }
        let ir: [&[f64]; 2] = [&in0[pos..pos + n], &in1[pos..pos + n]];
        {
            let (l, r) = ou.split_at_mut(1);
            ku.process_block(&ir, &mut [&mut l[0][pos..pos + n], &mut r[0][pos..pos + n]], n);
        }
        {
            let (l, r) = oo.split_at_mut(1);
            ko.process_block(&ir, &mut [&mut l[0][pos..pos + n], &mut r[0][pos..pos + n]], n);
        }
        {
            let (l, r) = of.split_at_mut(1);
            kf.process_block(&ir, &mut [&mut l[0][pos..pos + n], &mut r[0][pos..pos + n]], n);
        }
        pos += n;
    }
    assert_eq!(pos, TOTAL);
    for ch in 0..2 {
        for i in 0..TOTAL {
            assert_eq!(
                oo[ch][i].to_bits(),
                ou[ch][i].to_bits(),
                "ks_opt mismatch ch {ch} frame {i}: {} vs {}",
                oo[ch][i],
                ou[ch][i]
            );
            assert!(
                (of[ch][i] - ou[ch][i]).abs() <= 1e-13,
                "ks_fast err ch {ch} frame {i}: {:e}",
                (of[ch][i] - ou[ch][i]).abs()
            );
        }
    }

    // Verify FDN Pass F3 FastMath vs Optimized across wrap-around (>600 samples for 512-ring).
    let mut fo = fdn_opt::Dsp::new();
    let mut ff = fdn_fast::Dsp::new();
    fo.init(48_000.0); ff.init(48_000.0);
    fo.apply_sliders(); ff.apply_sliders();
    let mut ofo = [vec![0.0; TOTAL], vec![0.0; TOTAL]];
    let mut off = [vec![0.0; TOTAL], vec![0.0; TOTAL]];
    pos = 0;
    for &sz in &splits {
        let n = sz.min(TOTAL - pos);
        if n == 0 { break; }
        let ir: [&[f64]; 2] = [&in0[pos..pos + n], &in1[pos..pos + n]];
        {
            let (l, r) = ofo.split_at_mut(1);
            fo.process_block(&ir, &mut [&mut l[0][pos..pos + n], &mut r[0][pos..pos + n]], n);
        }
        {
            let (l, r) = off.split_at_mut(1);
            ff.process_block(&ir, &mut [&mut l[0][pos..pos + n], &mut r[0][pos..pos + n]], n);
        }
        pos += n;
    }
    for ch in 0..2 {
        for i in 0..TOTAL {
            assert!(
                (off[ch][i] - ofo[ch][i]).abs() <= 1e-14,
                "fdn_fast err ch {ch} frame {i}: {:e}",
                (off[ch][i] - ofo[ch][i]).abs()
            );
        }
    }
}
"#;

    let files = [
        ("ks_unopt.rs", ks_unopt.rust.as_str()),
        ("ks_opt.rs", ks_opt.rust.as_str()),
        ("ks_fast.rs", ks_fast.rust.as_str()),
        ("fdn_opt.rs", fdn_opt.rust.as_str()),
        ("fdn_fast.rs", fdn_fast.rust.as_str()),
    ];
    compile_and_run_rustc("pass_f2_f3_wrap", &files, main_src);
}
