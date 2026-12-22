use gedk_fx_compiler::{
    MemoryModules, NativeDspOptions, Severity, check_program, check_program_from_source, compile,
    compile_native_rust_dsp,
};

#[test]
fn s2_constant_branch_return_preserves_root_gfx_size() {
    let src = r#"
import { Box, Column, Knob } from "studio-ui-react";
import { createPlugin, useDsp, useParam } from "gedk/std";
function Gain() {
  const gain = useParam({ id: "gain", name: "Gain", unit: "x", default: 1, min: 0, max: 2, step: 0.01 });
  useDsp((input: SignalBus<2>, p: { gain: Signal }): SignalBus<2> => input.map((x) => x * p.gain), { gain });
  if (true) {
    return <Column width={240} height={140}><Knob param={gain} /></Column>;
  }
  return <Box width={99} height={99} />;
}
export default createPlugin(<Gain name="Spec Gain" inputs={["In L", "In R"]} outputs={["Out L", "Out R"]} />);
"#;
    let checked = check_program_from_source("fx.gedk", src).expect("should compile");
    let dsp = checked
        .emit_native_dsp(&NativeDspOptions::default())
        .expect("emit native dsp");
    assert_eq!(dsp.meta.gfx_size, Some((240, 140)));
    assert_eq!(dsp.params[0].wire_id, 3_165_055);
}

#[test]
fn s2_runtime_early_return_marks_continuation_dynamic() {
    let src = r#"
import { Box, Column, Knob } from "studio-ui-react";
import { createPlugin, useDsp, useParam } from "gedk/std";
function Gain() {
  const gain = useParam({ id: "gain", name: "Gain", default: 1, min: 0, max: 2, step: 0.01 });
  if (gain.value) return <Box width={100} height={60} />;
  useDsp((input: SignalBus<2>, p: { gain: Signal }): SignalBus<2> => input.map((x) => x * p.gain), { gain });
  return <Column width={240} height={140}><Knob param={gain} /></Column>;
}
export default createPlugin(<Gain name="Spec Gain" inputs={["In L", "In R"]} outputs={["Out L", "Out R"]} />);
"#;
    let diags = check_program_from_source("fx.gedk", src).expect_err("must reject conditional useDsp");
    assert!(
        diags
            .iter()
            .any(|d| d.severity == Severity::Error && d.code.as_deref() == Some("dsp-in-dynamic-context")),
        "expected dsp-in-dynamic-context, got: {diags:?}"
    );
}

#[test]
fn s3_aliased_module_constants_do_not_collide_in_cache() {
    let mut mods = MemoryModules::new();
    mods.insert(
        "consts.gedk",
        "export const LO = 0.25;\nexport const HI = 0.75;\n",
    );
    mods.insert(
        "lo.gedk",
        "import { LO as level } from \"./consts.gedk\";\nexport function getLo(): number { return level; }\n",
    );
    mods.insert(
        "hi.gedk",
        "import { HI as level } from \"./consts.gedk\";\nexport function getHi(): number { return level; }\n",
    );
    mods.insert(
        "fx.gedk",
        r#"
import { createPlugin, useDsp, useParam } from "gedk/std";
import { getLo } from "./lo.gedk";
import { getHi } from "./hi.gedk";
function App() {
  const _first = getLo();
  const gain = useParam({ id: "gain", name: "Gain", default: getHi(), min: 0, max: 1, step: 0.01 });
  useDsp((input: SignalBus<2>, p: { gain: Signal }): SignalBus<2> => input.map((x) => x * p.gain), { gain });
}
export default createPlugin(App, { name: "AliasConsts", inputs: ["L", "R"], outputs: ["L", "R"] });
"#,
    );
    let dsp = compile_native_rust_dsp("fx.gedk", &mods, &NativeDspOptions::default())
        .expect("aliased constants should compile");
    assert_eq!(dsp.params.len(), 1);
    assert!(
        (dsp.params[0].default - 0.75).abs() < 1e-12,
        "expected 0.75, got {}",
        dsp.params[0].default
    );
}

#[test]
fn s4_create_plugin_requires_canonical_import_and_rejects_local_or_unimported() {
    let unimported = r#"
import { useDsp, useParam } from "gedk/std";
function Gain() {
  const gain = useParam({ id: "gain", name: "Gain", default: 1, min: 0, max: 2, step: 0.01 });
  useDsp((input: SignalBus<2>, p: { gain: Signal }): SignalBus<2> => input.map((x) => x * p.gain), { gain });
}
export default createPlugin(Gain, { name: "Spec Gain", inputs: ["In L", "In R"], outputs: ["Out L", "Out R"] });
"#;
    let err1 = check_program_from_source("fx.gedk", unimported)
        .expect_err("unimported createPlugin must fail");
    assert!(
        err1.iter()
            .any(|d| d.code.as_deref() == Some("entry-requires-create-plugin")),
        "expected entry-requires-create-plugin, got: {err1:?}"
    );

    let local_fn = r#"
import { useDsp, useParam } from "gedk/std";
function createPlugin<T>(x: T): T { return x; }
function Gain() {
  const gain = useParam({ id: "gain", name: "Gain", default: 1, min: 0, max: 2, step: 0.01 });
  useDsp((input: SignalBus<2>, p: { gain: Signal }): SignalBus<2> => input.map((x) => x * p.gain), { gain });
}
export default createPlugin(Gain, { name: "Spec Gain", inputs: ["In L", "In R"], outputs: ["Out L", "Out R"] });
"#;
    let err2 = check_program_from_source("fx.gedk", local_fn)
        .expect_err("local createPlugin shadow must fail");
    assert!(
        err2.iter()
            .any(|d| d.code.as_deref() == Some("entry-requires-create-plugin")),
        "expected entry-requires-create-plugin, got: {err2:?}"
    );

    let aliased = r#"
import { createPlugin as makePlugin, useDsp, useParam } from "gedk/std";
function Gain() {
  const gain = useParam({ id: "gain", name: "Gain", default: 1, min: 0, max: 2, step: 0.01 });
  useDsp((input: SignalBus<2>, p: { gain: Signal }): SignalBus<2> => input.map((x) => x * p.gain), { gain });
}
export default makePlugin(Gain, { name: "Spec Gain", inputs: ["In L", "In R"], outputs: ["Out L", "Out R"] });
"#;
    let mut mods = MemoryModules::new();
    mods.insert("fx.gedk", aliased);
    check_program("fx.gedk", &mods).expect("aliased canonical createPlugin import must succeed");
}

#[test]
fn s5_parameter_only_effect_forwards_audio_in_jsfx() {
    let src = r#"
import { createPlugin, useParam } from "gedk/std";
function ParamOnly() {
  const gain = useParam({ id: "gain", name: "Gain", default: 1, min: 0, max: 4, step: 0.01 });
}
export default createPlugin(ParamOnly, { name: "ParamOnly", inputs: ["L", "R"], outputs: ["L", "R"] });
"#;
    let mut mods = MemoryModules::new();
    mods.insert("fx.gedk", src);
    let compiled = compile("fx.gedk", &mods).expect("compile param-only jsfx");
    let mut fx = gedk_ysfx_host::Effect::load(&compiled.jsfx).expect("load in ysfx");
    fx.set_sample_rate(48_000.0);
    fx.set_block_size(64);
    fx.init();
    let out = fx.process(&[vec![1.0, -0.5, 0.25], vec![-1.0, 0.5, 0.75]], 2);
    assert!((out[0][0] - 1.0).abs() < 1e-12);
    assert!((out[0][1] + 0.5).abs() < 1e-12);
    assert!((out[0][2] - 0.25).abs() < 1e-12);
    assert!((out[1][0] + 1.0).abs() < 1e-12);
    assert!((out[1][1] - 0.5).abs() < 1e-12);
    assert!((out[1][2] - 0.75).abs() < 1e-12);
}

#[test]
fn s9_overflow_preserves_signed_infinity_in_jsfx() {
    let src = r#"
import { bus, createPlugin, useDsp } from "gedk/std";
function OverflowProbe() {
  useDsp((input: SignalBus<2>): SignalBus<2> => bus(input[0] * input[0], -(input[1] * input[1])));
}
export default createPlugin(OverflowProbe, { name: "OverflowProbe", inputs: ["L", "R"], outputs: ["L", "R"] });
"#;
    let mut mods = MemoryModules::new();
    mods.insert("fx.gedk", src);
    let compiled = compile("fx.gedk", &mods).expect("compile overflow probe");
    let mut fx = gedk_ysfx_host::Effect::load(&compiled.jsfx).expect("load in ysfx");
    fx.set_sample_rate(48_000.0);
    fx.set_block_size(64);
    fx.init();
    let out = fx.process(&[vec![1e200], vec![1e200]], 2);
    assert!(
        out[0][0].is_infinite() && out[0][0].is_sign_positive(),
        "expected +Inf on JSFX ch0, got {}",
        out[0][0]
    );
    assert!(
        out[1][0].is_infinite() && out[1][0].is_sign_negative(),
        "expected -Inf on JSFX ch1, got {}",
        out[1][0]
    );
}

#[test]
fn verify1_s2_runtime_expressions_in_early_return_mark_continuation_dynamic() {
    let cases = [
        ("param binary comparison", "if (gain.value > 0) return <Box width={100} height={60} />;"),
        ("param computed string key", "if (gain[\"value\"] > 0) return <Box width={100} height={60} />;"),
        ("param optional computed key", "if (gain?.[\"value\"] > 0) return <Box width={100} height={60} />;"),
        ("param destructured value", "const { value } = gain; if (value > 0) return <Box width={100} height={60} />;"),
        ("param computed destructured value", "const { [\"value\"]: v } = gain; if (v > 0) return <Box width={100} height={60} />;"),
        ("param unary negation", "if (-gain.value) return <Box width={100} height={60} />;"),
        ("param unary plus", "if (+gain.value) return <Box width={100} height={60} />;"),
        ("param Math.abs", "if (Math.abs(gain.value)) return <Box width={100} height={60} />;"),
        ("param Math.max second arg", "if (Math.max(0, gain.value)) return <Box width={100} height={60} />;"),
        ("useState equality", "const [flag] = useState(false); if (flag === true) return <Box width={100} height={60} />;"),
    ];
    for (label, guard) in cases {
        let src = format!(
            r#"
import {{ createPlugin, useDsp, useParam, useState }} from "gedk/std";
function Gain() {{
  const gain = useParam({{ id: "gain", name: "Gain", default: 1, min: 0, max: 2, step: 0.01 }});
  {guard}
  useDsp((input: SignalBus<2>, p: {{ gain: Signal }}): SignalBus<2> => input.map((x) => x * p.gain), {{ gain }});
}}
export default createPlugin(Gain, {{ name: "Spec Gain", inputs: ["In L", "In R"], outputs: ["Out L", "Out R"] }});
"#
        );
        let diags = check_program_from_source("fx.gedk", &src)
            .expect_err(&format!("{label}: must reject conditional useDsp"));
        assert!(
            diags
                .iter()
                .any(|d| d.severity == Severity::Error && d.code.as_deref() == Some("dsp-in-dynamic-context")),
            "{label}: expected dsp-in-dynamic-context, got: {diags:?}"
        );
    }
}

#[test]
fn verify1_s5_midi_only_with_stereo_pins_zeroes_audio_in_both_rust_and_jsfx() {
    let src = r#"
import { createPlugin, useMidi } from "gedk/std";
function TransposeMidi() {
  useMidi((ev: MidiEvent) => {
    if (ev.kind === "noteOn" || ev.kind === "noteOff") {
      return { ...ev, note: ev.note + 12 };
    }
    return ev;
  });
}
export default createPlugin(TransposeMidi, { name: "TransposeMidi", inputs: ["L", "R"], outputs: ["L", "R"] });
"#;
    let mut mods = MemoryModules::new();
    mods.insert("fx.gedk", src);

    // 1. Run JSFX via gedk-ysfx-host with non-zero stereo audio + MIDI noteOn/noteOff.
    let compiled = compile("fx.gedk", &mods).expect("compile midi-only jsfx");
    let mut fx = gedk_ysfx_host::Effect::load(&compiled.jsfx).expect("load midi-only in ysfx");
    fx.set_sample_rate(48_000.0);
    fx.set_block_size(64);
    fx.init();
    assert!(fx.send_midi(0, &[0x90, 60, 100]));
    assert!(fx.send_midi(2, &[0x80, 60, 0]));
    let in_l = vec![1.0_f64, -0.5, 0.25, 0.75];
    let in_r = vec![-1.0_f64, 0.5, -0.25, 0.125];
    let jsfx_audio = fx.process(&[in_l.clone(), in_r.clone()], 2);
    let jsfx_midi: Vec<(u32, Vec<u8>)> = fx
        .receive_midi()
        .into_iter()
        .map(|m| (m.offset, m.bytes))
        .collect();

    assert_eq!(jsfx_audio[0], vec![0.0_f64; 4], "JSFX ch0 must be zeroed");
    assert_eq!(jsfx_audio[1], vec![0.0_f64; 4], "JSFX ch1 must be zeroed");
    assert_eq!(
        jsfx_midi,
        vec![(0, vec![0x90, 72, 100]), (2, vec![0x80, 72, 0])]
    );

    // 2. Compile and run generated Rust Dsp with identical inputs and assert parity.
    let native = compile_native_rust_dsp("fx.gedk", &mods, &NativeDspOptions::default())
        .expect("compile midi-only rust");
    let dir = tempfile::tempdir().expect("tempdir");
    let dsp_rs = dir.path().join("dsp.rs");
    let main_rs = dir.path().join("main.rs");
    let bin = dir.path().join("probe");
    std::fs::write(&dsp_rs, &native.rust).expect("write dsp.rs");
    std::fs::write(
        &main_rs,
        r#"
mod dsp;
fn main() {
    let mut d = dsp::Dsp::new();
    d.init(48000.0);
    d.set_host_block_size(64);
    d.push_midi_short(0, 0x90, 60, 100);
    d.push_midi_short(2, 0x80, 60, 0);
    let in_l = [1.0_f64, -0.5, 0.25, 0.75];
    let in_r = [-1.0_f64, 0.5, -0.25, 0.125];
    let mut out_l = [99.0_f64; 4];
    let mut out_r = [99.0_f64; 4];
    {
        let mut outs: [&mut [f64]; 2] = [&mut out_l, &mut out_r];
        d.process_block(&[&in_l, &in_r], &mut outs, 4);
    }
    assert_eq!(out_l, [0.0_f64; 4]);
    assert_eq!(out_r, [0.0_f64; 4]);
    let mut midi = Vec::new();
    d.drain_midi_out(|off, bytes| midi.push((off, bytes.to_vec())));
    assert_eq!(midi, vec![(0, vec![0x90, 72, 100]), (2, vec![0x80, 72, 0])]);
}
"#,
    )
    .expect("write main.rs");
    let rustc = std::process::Command::new("rustc")
        .arg("--edition=2024")
        .arg(&main_rs)
        .arg("-o")
        .arg(&bin)
        .output()
        .expect("spawn rustc");
    assert!(
        rustc.status.success(),
        "rustc failed: {}",
        String::from_utf8_lossy(&rustc.stderr)
    );
    let run = std::process::Command::new(&bin).output().expect("run probe");
    assert!(
        run.status.success(),
        "Rust midi-only parity probe failed: {}",
        String::from_utf8_lossy(&run.stderr)
    );
}
