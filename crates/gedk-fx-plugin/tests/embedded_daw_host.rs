//! End-to-end embedded DAW-host workspace integration test (Spec #140, Seam 2).
//!
//! Generates four crates inside a temporary Cargo workspace:
//! 1. Sidechain audio effect (`GenerationMode::Library`).
//! 2. Polyphonic instrument with 32 sliders and a default-on `Toggle` (`GenerationMode::Library`).
//! 3. MIDI effect using `midisend` with zero audio outputs (`GenerationMode::Library`).
//! 4. Runtime-compiled audio effect (`GenerationMode::DynamicAbi`).
//!
//! Verifies:
//! - Lean dependency graph via `cargo metadata`: zero `nih_plug`, `baseview`, `cpal`, or `midir`.
//! - Linear compile time and default-stack `rustc` compilation without `RUST_MIN_STACK`.
//! - Mixed `Vec<Box<dyn Device>>` chain (MIDI -> instrument -> sidechain effect) with host
//!   transport, sidechain audio, and sample-accurate linear automation ramps.
//! - Loading the `GenerationMode::DynamicAbi` shared library through `DynamicDevice::load` as
//!   `Box<dyn Device>`.

mod common;

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::fs;
use std::path::Path;
use std::process::Command;
use std::time::Instant;

use common::shared_cache_dir;
use gedk_fx_compiler::MemoryModules;
use gedk_fx_plugin::{
    CrateGenConfig, DependencySpec, GenerationMode, PluginBuildRequest, build_plugin,
    runtime_crate_dir,
};
use serde_json::Value;

const SIDECHAIN_DUCK_FXUI: &str = r##"
import { bus, createPlugin, host, useDsp, useParam } from "gedk/std";

function SidechainDuck() {
  const gain = useParam({
    name: "Output Gain",
    unit: "x",
    default: 1,
    min: 0,
    max: 2,
    step: 0.01,
  });
  const duckDepth = useParam({
    name: "Duck Depth",
    unit: "%",
    default: 0.5,
    min: 0,
    max: 1,
    step: 0.01,
  });

  useDsp((input: SignalBus<4>, p: { gain: Signal; duckDepth: Signal }) => {
    const transportScale = host.playState > 0 ? host.tempo / 120 : 1;
    const sc = Math.min(1, Math.max(Math.abs(input[2]), Math.abs(input[3])));
    const duck = 1 - p.duckDepth * sc;
    const scale = p.gain * duck * transportScale;
    return bus(input[0] * scale, input[1] * scale);
  }, { gain, duckDepth });

  return null;
}

export default createPlugin(SidechainDuck, {
  name: "Sidechain Duck",
  description: "Stereo ducker with sidechain bus",
  buses: {
    main: {
      inputs: ["L", "R"],
      outputs: ["L", "R"],
    },
    auxInputs: [
      { name: "Sidechain", channels: ["SC L", "SC R"], optional: true },
    ],
  },
});
"##;

const MIDI_TRANSPOSER_GEDK: &str = r#"
import { createPlugin, useMidi, useParam } from "gedk/std";

function MidiTransposer() {
  const semitones = useParam({
    name: "Semitones",
    default: 12,
    min: -24,
    max: 24,
    step: 1,
  });

  useMidi((ev, p: { semitones: number }) => {
    if (ev.kind === "noteOn" || ev.kind === "noteOff") {
      const note = Math.max(0, Math.min(127, ev.note + p.semitones));
      return { ...ev, note };
    }
    return ev;
  }, { semitones });

  return null;
}

export default createPlugin(MidiTransposer, {
  name: "MIDI Transposer",
  description: "Transposes incoming MIDI notes by semitones",
  inputs: [],
  outputs: [],
});
"#;

const DYN_GAIN_GEDK: &str = r#"
import { bus, createPlugin, useDsp, useParam } from "gedk/std";

function DynamicGain() {
  const gain = useParam({
    name: "Gain",
    default: 0.75,
    min: 0,
    max: 2,
    step: 0.01,
  });

  useDsp((input: SignalBus<2>, p: { gain: Signal }) => {
    return bus(input[0] * p.gain, input[1] * p.gain);
  }, { gain });

  return null;
}

export default createPlugin(DynamicGain, {
  name: "Dynamic Gain",
  description: "Runtime-compiled stereo gain stage",
  inputs: ["L", "R"],
  outputs: ["L", "R"],
});
"#;

fn poly_synth_32_source() -> String {
    let mut src = String::from(
        r#"
import { bus, createPlugin, feedback, host, useDsp, useParam } from "gedk/std";

function PolySynth32() {
  const active = useParam({ name: "Active", default: 1, min: 0, max: 1, step: 1 });
  const level = useParam({ name: "Level", default: 0.5, min: 0, max: 1, step: 0.01 });
"#,
    );
    for i in 3..=32 {
        src.push_str(&format!(
            "  const trim{i} = useParam({{ name: \"Trim {i}\", default: 0, min: -12, max: 12, step: 0.5 }});\n"
        ));
    }
    src.push_str("  useDsp((_input: SignalBus<0>, p: {\n    active: Signal;\n    level: Signal;\n");
    for i in 3..=32 {
        src.push_str(&format!("    trim{i}: Signal;\n"));
    }
    src.push_str("  }) => {\n    const trimSum =\n");
    for i in 3..=32 {
        let sep = if i == 32 { ";" } else { " +" };
        src.push_str(&format!("      p.trim{i}{sep}\n"));
    }
    src.push_str(
        r#"    const gate = midiGate();
    const freq = midiFreq();
    const vel = midiVelocity();
    const on = gate > 0.5 && p.active > 0.5;
    const phase = feedback((prev) => prev + ((2 * Math.PI * freq) / host.sampleRate) * (on ? 1 : 0));
    const voice = vel * p.level * (0.6 + 0.25 * Math.sin(phase) + trimSum * 0);
    const sig = on ? voice : 0;
    return bus(sig, sig);
  }, {
    active,
    level,
"#,
    );
    for i in 3..=32 {
        src.push_str(&format!("    trim{i},\n"));
    }
    src.push_str(
        r#"  });
  return null;
}

export default createPlugin(PolySynth32, {
  name: "Poly Synth 32",
  description: "Polyphonic instrument with 32 sliders and a default-on toggle",
  inputs: [],
  outputs: ["L", "R"],
});
"#,
    );
    src
}

fn toml_path(path: &Path) -> String {
    format!("'{}'", path.to_string_lossy())
}

fn library_config(mode: GenerationMode) -> CrateGenConfig {
    CrateGenConfig {
        mode,
        runtime_dep: DependencySpec::Path(runtime_crate_dir()),
        emit_workspace_table: false,
        emit_profile_tables: false,
    }
}

fn generate_member(
    entry: &str,
    src: &str,
    mode: GenerationMode,
    member_dir: &Path,
    out_dir: &Path,
) {
    let mut mem = MemoryModules::new();
    mem.insert(entry, src);
    let mut req = PluginBuildRequest::new(entry, out_dir);
    req.mode = mode;
    req.build_dir = Some(member_dir.to_path_buf());
    req.crate_config = Some(library_config(mode));
    req.release = false;
    let built = build_plugin(&req, &mem)
        .unwrap_or_else(|e| panic!("generate {entry} ({mode:?}) failed: {e}"));
    let toml = fs::read_to_string(built.crate_dir.join("Cargo.toml")).expect("read Cargo.toml");
    assert!(
        !toml.contains("[workspace]"),
        "embedded member {entry} must omit [workspace]:\n{toml}"
    );
}

fn assert_lean_dependency_graph(manifest_path: &Path) {
    let cargo = std::env::var_os("CARGO").unwrap_or_else(|| "cargo".into());
    let output = Command::new(cargo)
        .args(["metadata", "--format-version", "1", "--manifest-path"])
        .arg(manifest_path)
        .env_remove("CARGO_TARGET_DIR")
        .output()
        .expect("run cargo metadata");
    assert!(
        output.status.success(),
        "cargo metadata failed:\n{}",
        String::from_utf8_lossy(&output.stderr)
    );

    let meta: Value = serde_json::from_slice(&output.stdout).expect("parse cargo metadata JSON");

    let mut id_to_name: BTreeMap<String, String> = BTreeMap::new();
    let mut host_id: Option<String> = None;
    for pkg in meta["packages"].as_array().expect("packages array") {
        let id = pkg["id"].as_str().expect("pkg id").to_string();
        let name = pkg["name"].as_str().expect("pkg name").to_string();
        if name == "embedded-daw-host" {
            host_id = Some(id.clone());
        }
        id_to_name.insert(id, name);
    }
    let host_id = host_id.expect("embedded-daw-host package in cargo metadata");

    let mut adj: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for node in meta["resolve"]["nodes"].as_array().expect("resolve.nodes") {
        let id = node["id"].as_str().expect("node id").to_string();
        let deps = node["dependencies"]
            .as_array()
            .expect("node dependencies")
            .iter()
            .filter_map(Value::as_str)
            .map(ToString::to_string)
            .collect();
        adj.insert(id, deps);
    }

    let mut visited = BTreeSet::new();
    let mut queue = VecDeque::new();
    queue.push_back(host_id);
    let mut resolved_names = BTreeSet::new();
    while let Some(id) = queue.pop_front() {
        if !visited.insert(id.clone()) {
            continue;
        }
        if let Some(name) = id_to_name.get(&id) {
            resolved_names.insert(name.clone());
        }
        if let Some(next) = adj.get(&id) {
            for dep in next {
                queue.push_back(dep.clone());
            }
        }
    }

    let forbidden = ["nih_plug", "baseview", "cpal", "midir"];
    for pkg_name in forbidden {
        assert!(
            !resolved_names.contains(pkg_name),
            "lean embedded host must not resolve `{pkg_name}`; resolved graph: {resolved_names:?}"
        );
        let in_workspace = id_to_name.values().any(|n| n == pkg_name);
        assert!(
            !in_workspace,
            "lean embedded workspace must not pull `{pkg_name}` anywhere in metadata"
        );
    }
}

const HOST_MAIN_RS: &str = r##"
#[cfg(feature = "dynamic-abi")]
use std::path::PathBuf;

use gedk_fx_plugin_runtime::{
    Device, MidiEvent, MidiEventData, ParamChange, ParamKind, ProcessContext, TransportInfo,
};

fn main() {
    // 1. Mixed `Vec<Box<dyn Device>>` chain: MIDI effect -> 32-slider poly synth -> sidechain effect.
    let mut chain: Vec<Box<dyn Device>> = vec![
        gedk_fx_midi_transposer::create_device(),
        gedk_fx_poly_synth_32::create_device(),
        gedk_fx_sidechain_duck::create_device(),
    ];

    for dev in &mut chain {
        dev.prepare(48_000.0, 64);
    }

    // Verify 32-slider poly synth metadata and default-on Toggle.
    let synth_spec = chain[1].spec();
    assert_eq!(synth_spec.params.len(), 32, "poly synth must expose 32 sliders");
    assert_eq!(
        synth_spec.params[0].kind,
        ParamKind::Toggle,
        "default-on 0..1 step 1 slider must classify as Toggle"
    );
    assert_eq!(synth_spec.params[0].default, 1.0);
    chain[1].set_max_voices(12);
    assert_eq!(chain[1].max_voices(), 12);

    // Stage 1: MIDI transposer shifts C4 (60) and E4 (64) up +12 semitones to C5 (72) and E5 (76).
    let frames = 64usize;
    let midi_in = [
        MidiEvent {
            sample_offset: 0,
            data: MidiEventData::NoteOn {
                channel: 0,
                key: 60,
                velocity: 0.8,
            },
        },
        MidiEvent {
            sample_offset: 8,
            data: MidiEventData::NoteOn {
                channel: 0,
                key: 64,
                velocity: 0.6,
            },
        },
    ];
    let mut stage1_midi_out = gedk_fx_plugin_runtime::MidiOutList::growing(0);
    {
        let mut empty_out: [&mut [&mut [f64]]; 0] = [];
        let mut ctx = ProcessContext {
            input_buses: &[],
            output_buses: &mut empty_out,
            frames,
            transport: TransportInfo {
                tempo: 180.0,
                play_state: 1,
                ..TransportInfo::default()
            },
            midi_in: &midi_in,
            midi_out: &mut stage1_midi_out,
            param_changes: &[],
        };
        chain[0].process_buses(&mut ctx);
    }
    assert_eq!(stage1_midi_out.len(), 2, "transposer must emit 2 transposed notes");
    let synth_midi: Vec<MidiEvent> = stage1_midi_out
        .iter()
        .filter_map(|m| MidiEvent::from_raw(m.sample_offset, &m.bytes))
        .collect();
    assert_eq!(synth_midi.len(), 2);
    match (&synth_midi[0].data, &synth_midi[1].data) {
        (
            MidiEventData::NoteOn { key: k0, .. },
            MidiEventData::NoteOn { key: k1, .. },
        ) => {
            assert_eq!(*k0, 72, "60 + 12 must transpose to 72");
            assert_eq!(*k1, 76, "64 + 12 must transpose to 76");
        }
        other => panic!("unexpected transposed MIDI events: {other:?}"),
    }

    // Stage 2: Polyphonic instrument renders audio from the transposed chord.
    let mut synth_l = vec![0.0_f64; frames];
    let mut synth_r = vec![0.0_f64; frames];
    let mut unused_midi = gedk_fx_plugin_runtime::MidiOutList::growing(0);
    {
        let mut out_bus: [&mut [f64]; 2] = [&mut synth_l, &mut synth_r];
        let mut out_buses: [&mut [&mut [f64]]; 1] = [&mut out_bus];
        let mut ctx = ProcessContext {
            input_buses: &[],
            output_buses: &mut out_buses,
            frames,
            transport: TransportInfo {
                tempo: 180.0,
                play_state: 1,
                ..TransportInfo::default()
            },
            midi_in: &synth_midi,
            midi_out: &mut unused_midi,
            param_changes: &[],
        };
        chain[1].process_buses(&mut ctx);
    }
    assert!(
        synth_l.iter().all(|v| v.is_finite()) && synth_l.iter().any(|&v| v.abs() > 0.1),
        "poly synth must render audible signal"
    );

    // Stage 3A: Sidechain effect with host transport (tempo=180, play_state=1 -> 1.5x)
    // and a sample-accurate linear automation ramp on `gain` from 0.5 -> 1.5 over 32 samples.
    chain[2].set_param(0, 0.5);
    chain[2].set_param(1, 0.5);
    let silent_sc = vec![0.0_f64; frames];
    let mut ramp_l = vec![0.0_f64; frames];
    let mut ramp_r = vec![0.0_f64; frames];
    let ramp = [ParamChange::linear(0, 0, 1.5, 32)];
    {
        let main_in: [&[f64]; 2] = [&synth_l, &synth_r];
        let sc_in: [&[f64]; 2] = [&silent_sc, &silent_sc];
        let in_buses: [&[&[f64]]; 2] = [&main_in, &sc_in];
        let mut out_bus: [&mut [f64]; 2] = [&mut ramp_l, &mut ramp_r];
        let mut out_buses: [&mut [&mut [f64]]; 1] = [&mut out_bus];
        let mut ctx = ProcessContext {
            input_buses: &in_buses,
            output_buses: &mut out_buses,
            frames,
            transport: TransportInfo {
                tempo: 180.0,
                play_state: 1,
                ..TransportInfo::default()
            },
            midi_in: &[],
            midi_out: &mut unused_midi,
            param_changes: &ramp,
        };
        chain[2].process_buses(&mut ctx);
    }
    let ratio_start = ramp_l[0] / synth_l[0];
    let ratio_mid = ramp_l[16] / synth_l[16];
    let ratio_end = ramp_l[40] / synth_l[40];
    assert!(
        ratio_start < ratio_mid && ratio_mid < ratio_end,
        "sample-accurate ramp must increase monotonically: start={ratio_start}, mid={ratio_mid}, end={ratio_end}"
    );
    // At sample 40 (past the 32-sample ramp): gain=1.5 * duck=1.0 * transport(180/120)=1.5 = 2.25.
    assert!(
        (ratio_end - 2.25).abs() < 1e-6,
        "expected transport*gain ratio 2.25 after ramp, got {ratio_end}"
    );

    // Stage 3B: Sidechain ducking with external sidechain bus = 0.8 (duckDepth=0.5 -> duck=0.6).
    chain[2].set_param(0, 1.0);
    let loud_sc = vec![0.8_f64; frames];
    let mut duck_l = vec![0.0_f64; frames];
    let mut duck_r = vec![0.0_f64; frames];
    {
        let main_in: [&[f64]; 2] = [&synth_l, &synth_r];
        let sc_in: [&[f64]; 2] = [&loud_sc, &loud_sc];
        let in_buses: [&[&[f64]]; 2] = [&main_in, &sc_in];
        let mut out_bus: [&mut [f64]; 2] = [&mut duck_l, &mut duck_r];
        let mut out_buses: [&mut [&mut [f64]]; 1] = [&mut out_bus];
        let mut ctx = ProcessContext {
            input_buses: &in_buses,
            output_buses: &mut out_buses,
            frames,
            transport: TransportInfo {
                tempo: 120.0,
                play_state: 1,
                ..TransportInfo::default()
            },
            midi_in: &[],
            midi_out: &mut unused_midi,
            param_changes: &[],
        };
        chain[2].process_buses(&mut ctx);
    }
    for i in 0..frames {
        let expected = synth_l[i] * 0.6;
        assert!(
            (duck_l[i] - expected).abs() < 1e-6,
            "sidechain ducking mismatch at frame {i}: got {}, expected {expected}",
            duck_l[i]
        );
    }

    // 3. DynamicAbi host loading via `DynamicDevice::load` into `Box<dyn Device>`.
    #[cfg(feature = "dynamic-abi")]
    {
        let dylib_arg = std::env::args()
            .nth(1)
            .expect("dynamic-abi build requires dylib path argument");
        let dylib_path = PathBuf::from(dylib_arg);
        let mut dyn_dev: Box<dyn Device> = Box::new(
            gedk_fx_plugin_runtime::DynamicDevice::load(&dylib_path)
                .expect("DynamicDevice::load"),
        );
        assert_eq!(dyn_dev.spec().name, "Dynamic Gain");
        dyn_dev.prepare(48_000.0, frames);
        dyn_dev.set_param(0, 0.5);

        let mut dyn_l = vec![0.0_f64; frames];
        let mut dyn_r = vec![0.0_f64; frames];
        {
            let in_bus: [&[f64]; 2] = [&duck_l, &duck_r];
            let in_buses: [&[&[f64]]; 1] = [&in_bus];
            let mut out_bus: [&mut [f64]; 2] = [&mut dyn_l, &mut dyn_r];
            let mut out_buses: [&mut [&mut [f64]]; 1] = [&mut out_bus];
            let mut ctx = ProcessContext {
                input_buses: &in_buses,
                output_buses: &mut out_buses,
                frames,
                transport: TransportInfo::default(),
                midi_in: &[],
                midi_out: &mut unused_midi,
                param_changes: &[],
            };
            dyn_dev.process_buses(&mut ctx);
        }
        for i in 0..frames {
            assert!(
                (dyn_l[i] - duck_l[i] * 0.5).abs() < 1e-9,
                "dynamic-abi L mismatch at {i}: got {}, expected {}",
                dyn_l[i],
                duck_l[i] * 0.5
            );
            assert!(
                (dyn_r[i] - duck_r[i] * 0.5).abs() < 1e-9,
                "dynamic-abi R mismatch at {i}: got {}, expected {}",
                dyn_r[i],
                duck_r[i] * 0.5
            );
        }
    }
}
"##;

#[test]
fn embedded_daw_host_workspace_runs_chain_panels_theming_and_dynamic_abi() {
    let ws = tempfile::tempdir().expect("temp workspace");
    let ws_root = ws.path();
    let target_dir = shared_cache_dir().join("cargo-target");
    let cargo = std::env::var_os("CARGO").unwrap_or_else(|| "cargo".into());

    // 1. Generate the 3 embedded crates (`Library` x3) with `emit_workspace_table: false`.
    let synth_src = poly_synth_32_source();
    let gen_start = Instant::now();
    generate_member(
        "sidechain_duck.gedk",
        SIDECHAIN_DUCK_FXUI,
        GenerationMode::Library,
        &ws_root.join("sidechain_duck"),
        ws_root,
    );
    generate_member(
        "poly_synth_32.gedk",
        &synth_src,
        GenerationMode::Library,
        &ws_root.join("poly_synth_32"),
        ws_root,
    );
    generate_member(
        "midi_transposer.gedk",
        MIDI_TRANSPOSER_GEDK,
        GenerationMode::Library,
        &ws_root.join("midi_transposer"),
        ws_root,
    );
    let gen_elapsed = gen_start.elapsed();
    assert!(
        gen_elapsed.as_secs_f64() < 15.0,
        "code generation for 32-slider synth + panels took too long: {gen_elapsed:?}"
    );

    // 2. Build the 5th effect via `GenerationMode::DynamicAbi` into a shared library.
    let dyn_out = ws_root.join("dyn_out");
    let mut dyn_mem = MemoryModules::new();
    dyn_mem.insert("dyn_gain.gedk", DYN_GAIN_GEDK);
    let mut dyn_req = PluginBuildRequest::new("dyn_gain.gedk", &dyn_out);
    dyn_req.mode = GenerationMode::DynamicAbi;
    dyn_req.cache_dir = Some(shared_cache_dir());
    dyn_req.release = false;
    let dyn_built = build_plugin(&dyn_req, &dyn_mem).expect("build DynamicAbi library");
    let dyn_lib_path = dyn_built
        .dynamic_abi_library
        .expect("dynamic_abi_library path");
    assert!(dyn_lib_path.is_file(), "missing {}", dyn_lib_path.display());

    // 3. Create the lean embedded DAW host binary crate inside the temp workspace.
    let host_dir = ws_root.join("daw_host");
    fs::create_dir_all(host_dir.join("src")).expect("create daw_host/src");
    let runtime_toml = toml_path(&runtime_crate_dir());
    fs::write(
        host_dir.join("Cargo.toml"),
        format!(
            r#"[package]
name = "embedded-daw-host"
version = "0.1.0"
edition = "2024"
publish = false

[features]
default = []
dynamic-abi = ["gedk-fx-plugin-runtime/dynamic-abi-host"]

[dependencies]
gedk-fx-plugin-runtime = {{ path = {runtime_toml}, default-features = false }}
gedk-fx-sidechain-duck = {{ path = "../sidechain_duck" }}
gedk-fx-poly-synth-32 = {{ path = "../poly_synth_32" }}
gedk-fx-midi-transposer = {{ path = "../midi_transposer" }}
"#
        ),
    )
    .expect("write daw_host/Cargo.toml");
    fs::write(host_dir.join("src/main.rs"), HOST_MAIN_RS).expect("write daw_host/src/main.rs");

    fs::write(
        ws_root.join("Cargo.toml"),
        r#"[workspace]
resolver = "3"
members = [
    "sidechain_duck",
    "poly_synth_32",
    "midi_transposer",
    "daw_host",
]
"#,
    )
    .expect("write workspace Cargo.toml");

    let ws_lock = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../Cargo.lock");
    if ws_lock.is_file() {
        let _ = fs::copy(ws_lock, ws_root.join("Cargo.lock"));
    }

    // 4. Verify the lean host's resolved dependency graph contains ZERO forbidden crates.
    assert_lean_dependency_graph(&host_dir.join("Cargo.toml"));

    // 5. Build and run the lean host WITHOUT `RUST_MIN_STACK` to prove default-stack compile.
    let build_lean = Command::new(&cargo)
        .args(["run", "--manifest-path"])
        .arg(host_dir.join("Cargo.toml"))
        .arg("--target-dir")
        .arg(&target_dir)
        .env_remove("CARGO_TARGET_DIR")
        .env_remove("RUST_MIN_STACK")
        .output()
        .expect("run lean embedded-daw-host");
    assert!(
        build_lean.status.success(),
        "lean embedded-daw-host failed:\nstdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&build_lean.stdout),
        String::from_utf8_lossy(&build_lean.stderr)
    );

    // 6. Build and run with `dynamic-abi` enabled to verify `DynamicDevice::load` end-to-end.
    let run_dyn = Command::new(&cargo)
        .args(["run", "--features", "dynamic-abi", "--manifest-path"])
        .arg(host_dir.join("Cargo.toml"))
        .arg("--target-dir")
        .arg(&target_dir)
        .arg("--")
        .arg(&dyn_lib_path)
        .env_remove("CARGO_TARGET_DIR")
        .env_remove("RUST_MIN_STACK")
        .output()
        .expect("run embedded-daw-host with dynamic-abi");
    assert!(
        run_dyn.status.success(),
        "embedded-daw-host --features dynamic-abi failed:\nstdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&run_dyn.stdout),
        String::from_utf8_lossy(&run_dyn.stderr)
    );
}
