//! End-to-end CLAP 1.2 host integration tests for built native `.clap` bundles.
//!
//! Builds real `.clap` bundles from `.gedk` effects, loads `clap_entry`
//! through `libloading`, drives audio/parameters/state/MIDI/GUI/probes through the
//! CLAP C ABI, and verifies sample-for-sample agreement with `gedk-ysfx-host`.

mod common;

use std::ffi::{CStr, c_char};
use std::path::Path;

use common::clap::*;
use common::{
    F32_TOL, Inspector, as_f32_signal, assert_audio_close, examples_dir, exports_inspector,
    shared_cache_dir, stereo_signal,
};
use gedk_fx_compiler::{FsModules, MemoryModules, compile};
use gedk_fx_plugin::{PluginBuildRequest, build_clap_plugin};
use gedk_ysfx_host::Effect as JsfxEffect;

fn request(entry: &str, out: &Path) -> PluginBuildRequest {
    let mut req = PluginBuildRequest::new(entry, out);
    req.release = false;
    req.cache_dir = Some(shared_cache_dir());
    req
}

fn cstr_from_buf(buf: &[c_char]) -> String {
    unsafe { CStr::from_ptr(buf.as_ptr()).to_string_lossy().into_owned() }
}

fn param_info(clap: &LoadedClapPlugin, index: u32) -> ClapParamInfo {
    let params = clap
        .ext::<ClapPluginParams>(c"clap.params")
        .expect("clap.params");
    let mut info: ClapParamInfo = unsafe { std::mem::zeroed() };
    assert!(unsafe { (params.get_info)(clap.plugin, index, &mut info) });
    info
}

// ---------------------------------------------------------------------------
// 1. Slider-only `.gedk` effect (`examples/stereo_lowpass.gedk`)

#[test]
fn stereo_lowpass_ts_clap_matches_ysfx_and_persists_state() {
    let modules = FsModules::new(examples_dir());
    let out_dir = tempfile::tempdir().expect("tempdir");
    let built = build_clap_plugin(&request("stereo_lowpass.gedk", out_dir.path()), &modules)
        .expect("build stereo_lowpass.clap");
    assert!(
        built.clap_bundle.exists(),
        "missing {}",
        built.clap_bundle.display()
    );
    #[cfg(target_os = "macos")]
    {
        assert!(built.clap_bundle.join("Contents/Info.plist").is_file());
        assert!(built.clap_binary_path().is_file());
    }

    let jsfx_compiled = compile("stereo_lowpass.gedk", &modules).expect("compile JSFX");
    let mut jsfx = JsfxEffect::load(&jsfx_compiled.jsfx).expect("load ysfx");

    let mut clap = LoadedClapPlugin::load(&built.clap_binary_path());
    assert_eq!(clap.descriptor_id(), "com.gedk.stereo-lowpass");
    assert_eq!(clap.descriptor_name(), "Stereo lowpass");

    // Slider-only effect exposes no GUI, and production builds export no inspector.
    assert!(clap.ext::<ClapPluginGui>(c"clap.gui").is_none());
    assert!(
        !exports_inspector(&clap.lib),
        "production build must not export gedk_fx_inspector_*"
    );

    let ports = clap
        .ext::<ClapPluginAudioPorts>(c"clap.audio-ports")
        .expect("clap.audio-ports");
    assert_eq!(unsafe { (ports.count)(clap.plugin, true) }, 1);
    assert_eq!(unsafe { (ports.count)(clap.plugin, false) }, 1);
    let mut in_info: ClapAudioPortInfo = unsafe { std::mem::zeroed() };
    assert!(unsafe { (ports.get)(clap.plugin, 0, true, &mut in_info) });
    assert_eq!(in_info.channel_count, 2);

    // nih-plug exposes normalized values; text conversion carries the unit.
    let params = clap
        .ext::<ClapPluginParams>(c"clap.params")
        .expect("clap.params");
    assert_eq!(unsafe { (params.count)(clap.plugin) }, 1);
    let info = param_info(&clap, 0);
    assert_eq!(cstr_from_buf(&info.name), "Cutoff (Hz)");
    assert_eq!((info.min_value, info.max_value), (0.0, 1.0));
    assert!(info.default_value > 0.0 && info.default_value < 1.0);
    assert_ne!(info.flags & CLAP_PARAM_IS_AUTOMATABLE, 0);
    let cutoff = info.id;
    let v1500 = clap.value_for_text(cutoff, "1500 Hz");
    let text = clap.text_for_value(cutoff, v1500);
    assert!(text.contains("Hz") && text.starts_with("1500"), "{text}");

    clap.activate(48_000.0, 256);
    let sig = stereo_signal(256);
    for &(hz, label) in &[
        (2000.0, "default 2000Hz"),
        (500.0, "sweep 500Hz"),
        (8000.0, "sweep 8000Hz"),
    ] {
        jsfx.set_slider(1, hz);
        let expected = jsfx.process(&as_f32_signal(&sig), 2);
        let value = clap.value_for_text(cutoff, &format!("{hz}"));
        let (actual, _) = clap.process(&sig, 2, 256, &[param_event(cutoff, value, 0)]);
        assert_audio_close(&expected, &actual, F32_TOL, label);
    }

    // State save and restore.
    let v1234 = clap.value_for_text(cutoff, "1234.5");
    let _ = clap.process(&sig, 2, 16, &[param_event(cutoff, v1234, 0)]);
    let saved = clap.save_state();
    assert!(!saved.is_empty());
    let v9000 = clap.value_for_text(cutoff, "9000");
    let _ = clap.process(&sig, 2, 16, &[param_event(cutoff, v9000, 0)]);
    assert!((clap.value(cutoff) - v9000).abs() < 1e-6);
    clap.load_state(&saved);
    assert!((clap.value(cutoff) - v1234).abs() < 1e-6);
}

// ---------------------------------------------------------------------------
// 2b. Rust gedk panel (`examples/gain_panel.gedk` with `gain_panel.panel.rs`)

#[test]
fn gain_panel_with_a_rust_panel_has_gui_meters_and_no_audio_allocs() {
    let modules = FsModules::new(examples_dir());
    let out_dir = tempfile::tempdir().expect("tempdir");
    let mut req = request("gain_panel.gedk", out_dir.path());
    req.enable_test_inspector = true;
    let built = build_clap_plugin(&req, &modules).expect("build gain_panel.clap");
    assert!(built.crate_dir.join("src/panel.rs").is_file());

    let jsfx_compiled = compile("gain_panel.gedk", &modules).expect("compile JSFX");
    let mut jsfx = JsfxEffect::load(&jsfx_compiled.jsfx).expect("load ysfx");

    let clap = LoadedClapPlugin::load(&built.clap_binary_path());
    assert_eq!(clap.descriptor_name(), "Gain Panel");

    let gui: &ClapPluginGui = unsafe {
        &*(clap
            .ext::<ClapPluginGui>(c"clap.gui")
            .expect("a Rust panel exposes clap.gui") as *const ClapPluginGui)
    };
    let api = if cfg!(target_os = "macos") {
        c"cocoa"
    } else if cfg!(target_os = "windows") {
        c"win32"
    } else {
        c"x11"
    };
    assert!(unsafe { (gui.is_api_supported)(clap.plugin, api.as_ptr(), false) });
    assert!(unsafe { (gui.create)(clap.plugin, api.as_ptr(), false) });
    let (mut w, mut h) = (0u32, 0u32);
    assert!(unsafe { (gui.get_size)(clap.plugin, &mut w, &mut h) });
    assert_eq!((w, h), (340, 200), "the size is the panel's `DevicePanel::SIZE`");

    let params = clap
        .ext::<ClapPluginParams>(c"clap.params")
        .expect("clap.params");
    assert_eq!(unsafe { (params.count)(clap.plugin) }, 3);
    let gain = clap.param_id(0);

    let mut clap = clap;
    clap.activate(48_000.0, 256);
    let sig = stereo_signal(128);
    jsfx.set_slider(1, -6.0);
    let expected = jsfx.process(&as_f32_signal(&sig), 2);
    let (actual, _) = clap.process(
        &sig,
        2,
        128,
        &[param_event(gain, clap.value_for_text(gain, "-6"), 0)],
    );
    assert_audio_close(&expected, &actual, F32_TOL, "gain_panel -6 dB");

    // `defineMeter` handles that the DSP writes are the plug-in's meters, in declaration order.
    let inspector = Inspector::new(&clap.lib);
    let i = inspector.last();
    assert_eq!(inspector.probe_count(i), 3);
    let reset = [param_event(gain, clap.value_for_text(gain, "0"), 0)];
    let probe_sig = vec![vec![0.2, -0.82, 0.1], vec![0.1, 0.4, -0.64]];
    let _ = clap.process(&probe_sig, 2, 3, &reset);
    let peak_l = inspector.probe(i, 0).expect("peakL");
    let peak_r = inspector.probe(i, 1).expect("peakR");
    let hold = inspector.probe(i, 2).expect("holdPeak");
    assert!((0.819..=0.82).contains(&peak_l), "peakL {peak_l}");
    assert!((0.639..=0.64).contains(&peak_r), "peakR {peak_r}");
    assert!((0.819..=0.82).contains(&hold), "holdPeak {hold}");

    inspector.reset_audio_allocs();
    for n in 0..8 {
        let value = clap.value_for_text(gain, &format!("{}", -(n as f64)));
        let _ = clap.process(&sig, 2, 128, &[param_event(gain, value, 7)]);
    }
    assert_eq!(inspector.audio_allocs(), 0, "process() allocated");
    unsafe { (gui.destroy)(clap.plugin) };
}

// ---------------------------------------------------------------------------
// 3. Latency (`pdc_delay`), tail (`ext_tail_size`), choice enum, and lock-free display buffers

#[test]
fn latency_tail_enum_and_lock_free_display_buffer_clap() {
    let src = r#"
import { bus, createPlugin, ringBuffer, useDsp, useParam, useSignal } from "gedk/std";

function ScopeProbe() {
  const mode = useParam({ name: "Mode", choices: ["Normal", "Invert"], default: 0 });
  const dsp = useDsp((input: SignalBus<2>, p: { mode: Signal }) => {
    const sign = p.mode >= 0.5 ? -1 : 1;
    const outL = input[0] * sign;
    const outR = input[1] * sign;
    return {
      output: bus(outL, outR),
      signals: { scope: ringBuffer((outL + outR) * 0.5, 16) },
      report: { latencySamples: 128, tailSamples: 2400 },
    };
  }, { mode });
  useSignal(dsp.scope, { name: "Scope" });
  return null;
}

export default createPlugin(ScopeProbe, {
  name: "Scope Delay Probe",
  description: "Scope Delay Probe",
  inputs: ["L", "R"],
  outputs: ["L", "R"],
});
"#;
    let mut mem = MemoryModules::new();
    mem.insert("scope_probe.gedk", src);
    let out_dir = tempfile::tempdir().expect("tempdir");
    let mut req = request("scope_probe.gedk", out_dir.path());
    req.enable_test_inspector = true;
    let built = build_clap_plugin(&req, &mem).expect("build scope_probe.clap");

    let mut clap = LoadedClapPlugin::load(&built.clap_binary_path());
    let info = param_info(&clap, 0);
    assert_ne!(info.flags & CLAP_PARAM_IS_STEPPED, 0);
    assert_eq!(clap.text_for_value(info.id, 1.0), "Invert");
    assert_eq!(clap.text_for_value(info.id, 0.0), "Normal");

    clap.activate(48_000.0, 64);
    let latency = clap
        .ext::<ClapPluginLatency>(c"clap.latency")
        .expect("clap.latency");
    assert_eq!(unsafe { (latency.get)(clap.plugin) }, 128);

    // Feed 16 ramp samples and read the triple-buffered display snapshot.
    let ramp: Vec<f64> = (0..16).map(|i| (i as f64 + 1.0) / 16.0).collect();
    let _ = clap.process(&[ramp.clone(), ramp.clone()], 2, 16, &[]);
    let tail = clap.ext::<ClapPluginTail>(c"clap.tail").expect("clap.tail");
    assert_eq!(unsafe { (tail.get)(clap.plugin) }, 2400);

    let inspector = Inspector::new(&clap.lib);
    let i = inspector.last();
    assert_eq!(inspector.display_count(i), 1);
    let snap = inspector.display(i, 0, 16);
    assert_eq!(snap.len(), 16);
    for (k, (&expected, &actual)) in ramp.iter().zip(&snap).enumerate() {
        assert!(
            (expected - actual).abs() < 1e-9,
            "scope[{k}]: expected {expected}, got {actual}"
        );
    }

    // Invert mode flips the signal sign.
    let (inverted, _) = clap.process(
        &[ramp.clone(), ramp.clone()],
        2,
        16,
        &[param_event(info.id, 1.0, 0)],
    );
    assert!((inverted[0][3] + ramp[3]).abs() < 1e-6, "{:?}", inverted[0]);
}

// ---------------------------------------------------------------------------
// 4. MIDI Note & CC CLAP instrument test

const MIDI_SYNTH: &str = r#"
import { bus, createPlugin, feedback, host, useDsp } from "gedk/std";

function MidiSynth() {
  useDsp((_input: SignalBus<0>) => {
    const freq = midiFreq();
    const vel = midiVelocity();
    const gate = midiGate();
    const cutoff = midiCc(74);
    const phase = feedback((prev) => (prev + freq / host.sampleRate) % 1);
    const sig = Math.sin(2 * Math.PI * phase) * vel * gate * (0.2 + 0.8 * cutoff);
    return bus(sig, sig);
  });
  return null;
}

export default createPlugin(MidiSynth, {
  name: "MIDI CLAP Synth",
  description: "MIDI CLAP Synth",
  tags: ["midi", "synth"],
  inputs: [],
  outputs: ["L", "R"],
});
"#;

#[test]
fn midi_note_and_cc_clap_synth_responds_to_clap_and_midi_events() {
    let mut mem = MemoryModules::new();
    mem.insert("midi_synth.gedk", MIDI_SYNTH);
    let out_dir = tempfile::tempdir().expect("tempdir");
    let built = build_clap_plugin(&request("midi_synth.gedk", out_dir.path()), &mem)
        .expect("build midi_synth.clap");

    let mut clap = LoadedClapPlugin::load(&built.clap_binary_path());
    let audio_ports = clap
        .ext::<ClapPluginAudioPorts>(c"clap.audio-ports")
        .unwrap();
    assert_eq!(unsafe { (audio_ports.count)(clap.plugin, true) }, 0);
    assert_eq!(unsafe { (audio_ports.count)(clap.plugin, false) }, 1);
    let note_ports = clap
        .ext::<ClapPluginNotePorts>(c"clap.note-ports")
        .expect("MIDI synth must expose clap.note-ports");
    assert_eq!(unsafe { (note_ports.count)(clap.plugin, true) }, 1);
    let mut np: ClapNotePortInfo = unsafe { std::mem::zeroed() };
    assert!(unsafe { (note_ports.get)(clap.plugin, 0, true, &mut np) });
    assert_ne!(np.supported_dialects & CLAP_NOTE_DIALECT_CLAP, 0);
    assert_ne!(np.supported_dialects & CLAP_NOTE_DIALECT_MIDI, 0);

    clap.activate(48_000.0, 128);
    let (silent, _) = clap.process(&[], 2, 64, &[]);
    assert!(silent[0].iter().all(|&v| v == 0.0));

    let (loud, _) = clap.process(
        &[],
        2,
        128,
        &[
            note_event(CLAP_EVENT_NOTE_ON, 69, 0.8, 0),
            midi_event(0xB0, 74, 127, 0),
        ],
    );
    let max_loud = loud[0].iter().map(|v| v.abs()).fold(0.0, f64::max);
    assert!(max_loud > 0.7, "expected loud note output, got {max_loud}");

    let (soft, _) = clap.process(&[], 2, 128, &[midi_event(0xB0, 74, 0, 0)]);
    let max_soft = soft[0].iter().map(|v| v.abs()).fold(0.0, f64::max);
    assert!(
        max_soft > 0.1 && max_soft < max_loud * 0.35,
        "expected CC 74=0 to attenuate output: soft={max_soft} loud={max_loud}"
    );

    let (after_off, _) = clap.process(&[], 2, 64, &[note_event(CLAP_EVENT_NOTE_OFF, 69, 0.0, 0)]);
    assert!(after_off[0].iter().all(|&v| v == 0.0));
}

/// A MIDI effect with no audio bus. It passes a NoteOn and NoteOff through. For each
/// CC 21 message it emits 8 CC 20 messages (`MAX_MIDI_FANOUT = 8`), so 128 CC 21 messages
/// fill the device's 1024-event output buffer before a trailing NoteOff at the same sample.
const NOTE_OFF_AFTER_1024_MESSAGES: &str = r#"
import { createPlugin, useMidi } from "gedk/std";

function LateNoteOff() {
  useMidi((ev) => {
    if (ev.kind === "noteOn" || ev.kind === "noteOff") {
      return ev;
    }
    if (ev.kind === "cc" && ev.controller === 21) {
      const cc20 = { kind: "cc", channel: 0, controller: 20, value: 0.5 };
      return [cc20, cc20, cc20, cc20, cc20, cc20, cc20, cc20];
    }
    return null;
  });
  return null;
}

export default createPlugin(LateNoteOff, {
  name: "Late Note Off",
  description: "Sends a NoteOff behind 1024 control changes",
  tags: ["midi"],
  inputs: [],
  outputs: [],
});
"#;

#[test]
fn a_clap_midi_effect_ends_its_note_when_the_device_drops_the_note_off() {
    let mut mem = MemoryModules::new();
    mem.insert("late_note_off.gedk", NOTE_OFF_AFTER_1024_MESSAGES);
    let out_dir = tempfile::tempdir().expect("tempdir");
    let built = build_clap_plugin(&request("late_note_off.gedk", out_dir.path()), &mem)
        .expect("build late_note_off.clap");
    let mut clap = LoadedClapPlugin::load(&built.clap_binary_path());
    clap.activate(48_000.0, 128);

    // The note starts on sample 0. On sample 10 of the same 64-frame block, 128 CC 21
    // triggers fill the 1024-event output buffer with CC 20 messages ahead of the NoteOff.
    let mut in_events = Vec::with_capacity(130);
    in_events.push(note_event(CLAP_EVENT_NOTE_ON, 69, 0.8, 0));
    for i in 0..128 {
        in_events.push(midi_event(0xB0, 21, (i & 127) as u8, 10));
    }
    in_events.push(note_event(CLAP_EVENT_NOTE_OFF, 69, 0.0, 10));
    let (_, events) = clap.process(&[], 0, 64, &in_events);

    let note_starts = |event: &&OutEvent| match event {
        OutEvent::Note { on, key, .. } => *on && *key == 69,
        OutEvent::Midi { data, .. } => data[0] & 0xf0 == 0x90 && data[1] == 69 && data[2] > 0,
        _ => false,
    };
    let note_ends = |event: &&OutEvent| match event {
        OutEvent::Note { on, key, .. } => !*on && *key == 69,
        OutEvent::Midi { data, .. } => {
            let status = data[0] & 0xf0;
            (status == 0x80 || (status == 0x90 && data[2] == 0)) && data[1] == 69
        }
        _ => false,
    };
    let control_changes = events
        .iter()
        .filter(|event| matches!(event, OutEvent::Midi { data, .. } if data[0] & 0xf0 == 0xb0))
        .count();
    assert_eq!(
        events.iter().filter(note_starts).count(),
        1,
        "the note starts"
    );
    assert_eq!(
        control_changes, 1024,
        "the device holds 1024 messages of the run"
    );
    // The device dropped its NoteOff. The plug-in ends the note that it sent, on the last
    // sample of the block.
    let ends: Vec<&OutEvent> = events.iter().filter(note_ends).collect();
    assert_eq!(
        ends,
        [&OutEvent::Note {
            time: 63,
            on: false,
            channel: 0,
            key: 69,
        }]
    );
}

#[test]
fn polyphonic_midi_chord_clap_sums_simultaneous_notes() {
    let src = MIDI_SYNTH
        .replace("MIDI CLAP Synth", "Poly CLAP Synth")
        .replace("    const cutoff = midiCc(74);\n", "")
        .replace(" * (0.2 + 0.8 * cutoff)", "");
    let mut mem = MemoryModules::new();
    mem.insert("poly_synth.gedk", &src);
    let out_dir = tempfile::tempdir().expect("tempdir");
    let built = build_clap_plugin(&request("poly_synth.gedk", out_dir.path()), &mem)
        .expect("build poly_synth.clap");
    assert!(built.dsp.meta.is_instrument);

    let frames = 128;
    let run = |notes: &[i16]| {
        let mut clap = LoadedClapPlugin::load(&built.clap_binary_path());
        clap.activate(48_000.0, frames as u32);
        let events: Vec<InEvent> = notes
            .iter()
            .map(|&k| note_event(CLAP_EVENT_NOTE_ON, k, 0.4, 0))
            .collect();
        let (out, _) = clap.process(&[], 2, frames, &events);
        (clap, out)
    };
    let (_a, only_c4) = run(&[60]);
    let (_b, only_g4) = run(&[67]);
    let (clap_chord, chord) = run(&[60, 67]);
    let expected_sum: Vec<Vec<f64>> = (0..2)
        .map(|c| {
            only_c4[c]
                .iter()
                .zip(&only_g4[c])
                .map(|(a, b)| a + b)
                .collect()
        })
        .collect();
    assert_audio_close(&expected_sum, &chord, 1e-6, "polyphonic C4+G4 chord sum");

    let (after_c4_off, _) = clap_chord.process(
        &[],
        2,
        frames,
        &[note_event(CLAP_EVENT_NOTE_OFF, 60, 0.0, 0)],
    );
    let peak_g4 = after_c4_off[0].iter().map(|v| v.abs()).fold(0.0, f64::max);
    assert!(
        peak_g4 > 0.35,
        "expected G4 to keep sounding after C4 release, peak={peak_g4}"
    );

    let (after_all_off, _) =
        clap_chord.process(&[], 2, 64, &[note_event(CLAP_EVENT_NOTE_OFF, 67, 0.0, 0)]);
    assert!(after_all_off[0].iter().all(|&v| v == 0.0));
}

// ---------------------------------------------------------------------------
// 5. Native Rust DSP effects: `serialize` state and FFT display buffers

#[test]
fn peak_hold_matches_ysfx_with_zero_audio_allocs_and_meter() {
    let modules = FsModules::new(examples_dir());
    let out_dir = tempfile::tempdir().expect("tempdir");
    let mut req = request("peak_hold.gedk", out_dir.path());
    req.enable_test_inspector = true;
    let built = build_clap_plugin(&req, &modules).expect("build peak_hold.clap");

    let jsfx_compiled = compile("peak_hold.gedk", &modules).expect("compile JSFX");
    let mut jsfx = JsfxEffect::load(&jsfx_compiled.jsfx).expect("load ysfx");

    let mut clap = LoadedClapPlugin::load(&built.clap_binary_path());
    clap.activate(48_000.0, 256);
    let sig = stereo_signal(256);
    let expected = jsfx.process(&as_f32_signal(&sig), 2);
    let inspector = Inspector::new(&clap.lib);
    let i = inspector.last();
    inspector.reset_audio_allocs();
    let (actual, _) = clap.process(&sig, 2, 256, &[]);
    assert_eq!(
        inspector.audio_allocs(),
        0,
        "peak_hold allocated on the audio thread"
    );
    assert_audio_close(&expected, &actual, F32_TOL, "peak_hold pass-through");
    let peak = inspector.probe(i, 0).expect("peak_hold meter probe");
    assert!(
        peak > 0.1,
        "peak_hold meter should track signal peak, got {peak}"
    );
}

#[test]
fn spectrum_publishes_fft_display_buffer_without_allocating() {
    let mut modules = MemoryModules::new();
    modules.insert(
        "spectrum.gedk",
        r#"
import { fftMagnitude } from "gedk/core";
import { bus, createPlugin, useDsp, useSignal } from "gedk/std";

function Spectrum() {
  const dsp = useDsp((input: SignalBus<2>) => {
    const mono = (input[0] + input[1]) * 0.5;
    const bins = fftMagnitude(mono, { size: 512, hop: 256, window: "hann" });
    return { output: bus(input[0], input[1]), signals: { bins } };
  });
  useSignal(dsp.bins, { name: "bins" });
  return null;
}

export default createPlugin(Spectrum, {
  name: "Spectrum",
  inputs: ["L", "R"],
  outputs: ["L", "R"],
});
"#,
    );
    let out_dir = tempfile::tempdir().expect("tempdir");
    let mut req = request("spectrum.gedk", out_dir.path());
    req.enable_test_inspector = true;
    let built = build_clap_plugin(&req, &modules).expect("build spectrum.clap");

    let jsfx_compiled = compile("spectrum.gedk", &modules).expect("compile JSFX");
    let mut jsfx = JsfxEffect::load(&jsfx_compiled.jsfx).expect("load ysfx");

    let mut clap = LoadedClapPlugin::load(&built.clap_binary_path());
    clap.activate(48_000.0, 256);
    let inspector = Inspector::new(&clap.lib);
    let i = inspector.last();
    assert_eq!(inspector.display_count(i), 1);

    // A 3 kHz sine lands in bin 32 of the 512-point FFT.
    let tone: Vec<f64> = (0..1024)
        .map(|n| 0.9 * (2.0 * std::f64::consts::PI * 3000.0 * n as f64 / 48_000.0).sin())
        .collect();
    inspector.reset_audio_allocs();
    for block in tone.chunks(256) {
        let input = vec![block.to_vec(), block.to_vec()];
        let expected = jsfx.process(&as_f32_signal(&input), 2);
        let (actual, _) = clap.process(&input, 2, 256, &[]);
        assert_audio_close(&expected, &actual, F32_TOL, "spectrum pass-through");
    }
    assert_eq!(
        inspector.audio_allocs(),
        0,
        "FFT path allocated on the audio thread"
    );

    let bins = inspector.display(i, 0, 256);
    assert_eq!(bins.len(), 256);
    let (peak_bin, peak) =
        bins.iter().enumerate().skip(1).fold(
            (0, 0.0),
            |acc, (k, &v)| if v > acc.1 { (k, v) } else { acc },
        );
    assert_eq!(peak_bin, 32, "bins: {bins:?}");
    assert!(peak > 0.5, "peak bin level {peak}");
}
