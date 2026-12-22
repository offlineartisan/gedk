#![allow(dead_code)]

use std::path::{Path, PathBuf};

use gedk_fx_plugin::{PluginBuildRequest, PluginFormat};

pub const F32_TOL: f64 = 2e-6;

pub fn examples_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../examples")
}

pub fn shared_cache_dir() -> PathBuf {
    let base = std::env::var_os("CARGO_TARGET_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../target"));
    base.join("gedk-fx-plugin-test-cache")
}

pub fn build_request(entry: &str, out: &Path, formats: Vec<PluginFormat>) -> PluginBuildRequest {
    let mut req = PluginBuildRequest::new(entry, out);
    req.formats = formats;
    req.release = false;
    req.cache_dir = Some(shared_cache_dir());
    req
}

pub fn stereo_signal(frames: usize) -> Vec<Vec<f32>> {
    let mut left = Vec::with_capacity(frames);
    let mut right = Vec::with_capacity(frames);
    for i in 0..frames {
        let t = i as f64 / 48_000.0;
        let l = 0.6 * (2.0 * std::f64::consts::PI * 220.0 * t).sin()
            + 0.25 * (2.0 * std::f64::consts::PI * 3500.0 * t).sin();
        let r = 0.5 * (2.0 * std::f64::consts::PI * 440.0 * t).cos()
            + 0.3 * (2.0 * std::f64::consts::PI * 6000.0 * t).sin();
        left.push(l as f32);
        right.push(r as f32);
    }
    vec![left, right]
}

pub fn as_f64_channels(signal: &[Vec<f32>]) -> Vec<Vec<f64>> {
    signal
        .iter()
        .map(|ch| ch.iter().map(|&v| f64::from(v)).collect())
        .collect()
}

pub fn assert_audio_close(expected: &[Vec<f64>], actual: &[Vec<f32>], tol: f64, label: &str) {
    assert_eq!(expected.len(), actual.len(), "{label}: channel count");
    for (ch, (e, a)) in expected.iter().zip(actual).enumerate() {
        assert_eq!(e.len(), a.len(), "{label}: ch {ch} length");
        for (i, (&ev, &av)) in e.iter().zip(a).enumerate() {
            let av64 = f64::from(av);
            let diff = (ev - av64).abs();
            assert!(
                diff <= tol && ev.is_finite() && av64.is_finite(),
                "{label}: ch {ch} sample {i}: expected {ev}, got {av64}, diff {diff} (tol {tol})"
            );
        }
    }
}

pub const MIDI_SYNTH_SRC: &str = r#"
import { bus, createPlugin, feedback, host, useDsp } from "gedk/std";

function MidiHostSynth() {
  useDsp((): SignalBus<2> => {
    const freq = midiFreq();
    const vel = midiVelocity();
    const gate = midiGate();
    const cutoff = midiCc(74);
    const phase = feedback((prev: Signal): Signal => (prev + freq / host.sampleRate) % 1);
    const sig = Math.sin(2 * Math.PI * phase) * vel * gate * (0.2 + 0.8 * cutoff);
    return bus(sig, sig);
  });
  return null;
}

export default createPlugin(MidiHostSynth, {
  name: "MIDI Host Synth",
  description: "MIDI Host Synth",
  tags: ["midi", "synth"],
  inputs: [],
  outputs: ["L", "R"],
});
"#;

pub const LATENCY_TAIL_SRC: &str = r#"
import { createPlugin, select, useDsp, useParam } from "gedk/std";

function LatencyTailProbe() {
  const mode = useParam({
    id: "mode",
    name: "Mode",
    choices: ["Normal", "Invert"],
    default: 0,
  });

  useDsp(
    (input: SignalBus<2>, p: { mode: Signal }) => {
      const sign = select(p.mode >= 0.5, -1, 1);
      return {
        output: input.map((x) => x * sign),
        report: {
          latencySamples: 128,
          tailSamples: 2400,
        },
      };
    },
    { mode },
  );
  return null;
}

export default createPlugin(LatencyTailProbe, {
  name: "Latency Tail Probe",
  description: "Latency Tail Probe",
  inputs: ["L", "R"],
  outputs: ["L", "R"],
});
"#;
