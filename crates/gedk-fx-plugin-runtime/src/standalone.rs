//! Standalone helpers: `--smoke-test` (always available) plus device enumeration and
//! standalone host entry points behind `standalone-io` / `nih-plug`.

use std::fmt::Write as _;

use crate::engine::{Engine, new_link};
use crate::json_fmt::{push_json_f64_or_null, push_json_str};
use crate::spec::{EffectSpec, NativeDsp};

/// Renders one offscreen pass of DSP and panel as JSON.
pub fn smoke_test_json<S: EffectSpec>(sample_rate: f64) -> String {
    const BLOCK: usize = 512;
    let link = new_link::<S>();
    let mut engine = Engine::<S>::new(link.clone());
    engine.prepare(sample_rate, BLOCK);
    if S::MIDI_INPUT.is_enabled() {
        engine.note_on(69, 0.8);
    }
    let mut peak = 0.0f64;
    let mut t = 0usize;
    for _ in 0..4 {
        for ch in 0..engine.num_inputs() {
            if let Some(buf) = engine.input_mut(ch) {
                for (i, s) in buf.iter_mut().enumerate() {
                    let n = (t + i) as f64 / sample_rate;
                    *s = 0.5 * (2.0 * std::f64::consts::PI * 440.0 * n).sin();
                }
            }
        }
        engine.run(BLOCK);
        for ch in 0..engine.num_outputs() {
            if let Some(out) = engine.output(ch) {
                peak = out.iter().fold(peak, |m, v| m.max(v.abs()));
            }
        }
        t += BLOCK;
    }
    engine.publish_telemetry();

    #[allow(unused_mut)]
    let (mut ui_rendered, mut ui_w, mut ui_h) = (false, 0, 0);
    #[cfg(feature = "gedk")]
    if let Some(spec) = S::GEDK_PANEL
        && let Some((w, h, len)) = crate::gedk_editor::render_headless::<S>(&spec, link)
    {
        ui_rendered = w > 0 && h > 0 && len >= (w * h * 4) as usize;
        ui_w = w;
        ui_h = h;
    }
    #[cfg(not(feature = "gedk"))]
    let _ = &link;

    let mut out = String::with_capacity(256);
    out.push_str("{\"name\":");
    push_json_str(&mut out, S::NAME);
    out.push_str(",\"clap_id\":");
    push_json_str(&mut out, S::CLAP_ID);
    let _ = write!(
        out,
        ",\"inputs\":{},\"outputs\":{},\"has_ui\":{},\"parameters\":[",
        S::Dsp::NUM_INPUTS,
        S::Dsp::NUM_OUTPUTS,
        S::UI_SIZE.is_some()
    );
    for (i, p) in S::PARAMS.iter().enumerate() {
        if i > 0 {
            out.push(',');
        }
        let _ = write!(out, "{{\"number\":{},\"name\":", p.number);
        push_json_str(&mut out, p.name);
        out.push_str(",\"default\":");
        push_json_f64_or_null(&mut out, p.default);
        out.push_str(",\"min\":");
        push_json_f64_or_null(&mut out, p.min);
        out.push_str(",\"max\":");
        push_json_f64_or_null(&mut out, p.max);
        out.push_str(",\"unit\":");
        push_json_str(&mut out, p.unit);
        out.push('}');
    }
    let _ = write!(
        out,
        "],\"sample_rate\":{},\"peak_output\":",
        sample_rate.round() as u64
    );
    push_json_f64_or_null(&mut out, peak);
    let _ = write!(
        out,
        ",\"latency\":{},\"tail\":{},\"ui_rendered\":{},\"ui_width\":{},\"ui_height\":{}}}",
        engine.latency_samples(),
        engine.tail_samples(),
        ui_rendered,
        ui_w,
        ui_h
    );
    out
}

/// Lists audio and MIDI devices via `gedk-fx-audio`.
#[cfg(feature = "standalone-io")]
pub fn list_devices() -> String {
    let audio = gedk_fx_audio::list_audio_devices();
    let midi_in = gedk_fx_audio::list_midi_inputs();
    let mut out = String::new();

    out.push_str("Audio Outputs:\n");
    if audio.outputs.is_empty() {
        out.push_str("  (none)\n");
    } else {
        for dev in &audio.outputs {
            let marker = if dev.is_default { " [default]" } else { "" };
            let _ = writeln!(out, "  {} ({}){}", dev.name, dev.host, marker);
        }
    }

    out.push_str("Audio Inputs:\n");
    if audio.inputs.is_empty() {
        out.push_str("  (none)\n");
    } else {
        for dev in &audio.inputs {
            let marker = if dev.is_default { " [default]" } else { "" };
            let _ = writeln!(out, "  {} ({}){}", dev.name, dev.host, marker);
        }
    }

    out.push_str("MIDI Inputs:\n");
    if midi_in.is_empty() {
        out.push_str("  (none)\n");
    } else {
        for dev in &midi_in {
            let _ = writeln!(out, "  {}", dev.name);
        }
    }
    out
}

/// Standalone `main`: handles `--smoke-test` and `--list-devices`, then launches the standalone host.
#[cfg(any(feature = "nih-plug", feature = "standalone-io"))]
pub fn main<S: EffectSpec>() {
    let args: Vec<String> = std::env::args().collect();
    let flag_value = |name: &str| {
        args.iter()
            .position(|a| a == name)
            .and_then(|i| args.get(i + 1))
            .cloned()
    };
    if args.iter().any(|a| a == "--smoke-test") {
        let sr = flag_value("--sample-rate")
            .and_then(|v| v.parse::<f64>().ok())
            .filter(|v| *v > 0.0)
            .unwrap_or(48_000.0);
        println!("{}", smoke_test_json::<S>(sr));
        return;
    }
    #[cfg(feature = "standalone-io")]
    if args.iter().any(|a| a == "--list-devices") {
        print!("{}", list_devices());
        return;
    }
    #[cfg(feature = "nih-plug")]
    {
        if !nih_plug::wrapper::standalone::nih_export_standalone::<crate::plugin::GedkPlugin<S>>() {
            std::process::exit(1);
        }
    }
}
