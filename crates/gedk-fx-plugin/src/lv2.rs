//! LV2 Turtle (`manifest.ttl` and `<slug>.ttl`) manifest generation.

use std::fmt::Write as _;

use gedk_fx_compiler::{CompiledNativeDsp, NativeParamCurve, NativeParamKind};

use crate::identity::{PluginIdentity, slugify, validate_lv2_uri};
use crate::latency_from_pdc;

/// LV2 port indices for one effect. Matches `gedk_fx_plugin_runtime::lv2::PortLayout::of`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Lv2Ports {
    /// Index of the first parameter port. Audio ports come before it.
    pub first_control: u32,
    /// Index of the MIDI input port, when the effect takes MIDI.
    pub midi: Option<u32>,
    /// Index of the latency output port, when the effect reports latency.
    pub latency: Option<u32>,
}

/// Computes the LV2 port layout: audio, then parameters, then MIDI, then latency.
pub fn lv2_ports(dsp: &CompiledNativeDsp) -> Lv2Ports {
    let first_control = (dsp.meta.num_inputs + dsp.meta.num_outputs) as u32;
    let mut next = first_control + dsp.params.len() as u32;
    let midi = dsp.has_midi_in.then(|| {
        next += 1;
        next - 1
    });
    let latency = (latency_from_pdc(dsp.pdc_delay) > 0).then_some(next);
    Lv2Ports {
        first_control,
        midi,
        latency,
    }
}

/// Returns the platform shared-library file name inside `<slug>.lv2/`.
pub fn lv2_binary_filename(slug: &str) -> String {
    if cfg!(target_os = "macos") {
        format!("{slug}.dylib")
    } else if cfg!(target_os = "windows") {
        format!("{slug}.dll")
    } else {
        format!("{slug}.so")
    }
}

/// Renders `<slug>.lv2/manifest.ttl`.
pub fn render_lv2_manifest_ttl(identity: &PluginIdentity, has_ui: bool) -> String {
    let bin = lv2_binary_filename(&identity.slug);
    let plugin_ttl = format!("{}.ttl", identity.slug);
    let mut out = String::new();
    out.push_str("@prefix lv2:  <http://lv2plug.in/ns/lv2core#> .\n");
    out.push_str("@prefix rdfs: <http://www.w3.org/2000/01/rdf-schema#> .\n");
    if has_ui {
        out.push_str("@prefix ui:   <http://lv2plug.in/ns/extensions/ui#> .\n");
    }
    out.push('\n');

    let _ = writeln!(out, "<{}>", identity.lv2_uri);
    let _ = writeln!(out, "    a lv2:Plugin ;");
    let _ = writeln!(out, "    lv2:binary <{bin}> ;");
    let _ = writeln!(out, "    rdfs:seeAlso <{plugin_ttl}> .");

    if has_ui {
        let ui_type = if cfg!(target_os = "macos") {
            "ui:CocoaUI"
        } else if cfg!(target_os = "windows") {
            "ui:WindowsUI"
        } else {
            "ui:X11UI"
        };
        out.push('\n');
        let _ = writeln!(out, "<{}#ui>", identity.lv2_uri);
        let _ = writeln!(out, "    a {ui_type} ;");
        let _ = writeln!(out, "    ui:binary <{bin}> ;");
        let _ = writeln!(out, "    rdfs:seeAlso <{plugin_ttl}> .");
    }
    out
}

/// Renders `<slug>.lv2/<slug>.ttl` describing ports, ranges, scale points, and UI.
pub fn render_lv2_plugin_ttl(
    identity: &PluginIdentity,
    dsp: &CompiledNativeDsp,
    has_ui: bool,
) -> String {
    render_lv2_plugin_ttl_with_state(identity, dsp, has_ui, false)
}

/// Renders `<slug>.ttl`. Set `has_state` when the effect saves `serialize`
/// state through `state:interface`.
pub fn render_lv2_plugin_ttl_with_state(
    identity: &PluginIdentity,
    dsp: &CompiledNativeDsp,
    has_ui: bool,
    has_state: bool,
) -> String {
    render_lv2_plugin_ttl_with_options(identity, dsp, has_ui, has_state, false)
}

/// Renders `<slug>.ttl` with explicit state and UI-resizability flags.
pub fn render_lv2_plugin_ttl_with_options(
    identity: &PluginIdentity,
    dsp: &CompiledNativeDsp,
    has_ui: bool,
    has_state: bool,
    resizable_ui: bool,
) -> String {
    let has_state = has_state || (has_ui && resizable_ui);
    let mut out = String::new();
    out.push_str("@prefix atom:   <http://lv2plug.in/ns/ext/atom#> .\n");
    out.push_str("@prefix doap:   <http://usefulinc.com/ns/doap#> .\n");
    out.push_str("@prefix foaf:   <http://xmlns.com/foaf/0.1/> .\n");
    out.push_str("@prefix lv2:    <http://lv2plug.in/ns/lv2core#> .\n");
    out.push_str("@prefix midi:   <http://lv2plug.in/ns/ext/midi#> .\n");
    out.push_str("@prefix pprops: <http://lv2plug.in/ns/ext/port-props#> .\n");
    out.push_str("@prefix rdf:    <http://www.w3.org/1999/02/22-rdf-syntax-ns#> .\n");
    out.push_str("@prefix rdfs:   <http://www.w3.org/2000/01/rdf-schema#> .\n");
    if has_state {
        out.push_str("@prefix state:  <http://lv2plug.in/ns/ext/state#> .\n");
    }
    if has_ui {
        out.push_str("@prefix ui:     <http://lv2plug.in/ns/extensions/ui#> .\n");
    }
    out.push_str("@prefix urid:   <http://lv2plug.in/ns/ext/urid#> .\n\n");

    let (minor_ver, micro_ver) = parse_lv2_version(&identity.version);
    let plugin_class = lv2_plugin_class(identity);

    let _ = writeln!(out, "<{}>", identity.lv2_uri);
    let _ = writeln!(out, "    a lv2:Plugin, {plugin_class} ;");
    let _ = writeln!(out, "    doap:name {} ;", ttl_str(&identity.name));
    let _ = writeln!(
        out,
        "    doap:maintainer [ foaf:name {} ; foaf:homepage <{}> ] ;",
        ttl_str(&identity.vendor),
        identity.url
    );
    let _ = writeln!(
        out,
        "    doap:license <https://opensource.org/licenses/MIT> ;"
    );
    let _ = writeln!(out, "    lv2:minorVersion {minor_ver} ;");
    let _ = writeln!(out, "    lv2:microVersion {micro_ver} ;");
    let _ = writeln!(out, "    lv2:optionalFeature lv2:hardRTCapable ;");
    if dsp.has_midi_in {
        let _ = writeln!(out, "    lv2:requiredFeature urid:map ;");
    } else if has_state {
        let _ = writeln!(out, "    lv2:optionalFeature urid:map ;");
    }
    if has_state {
        let _ = writeln!(out, "    lv2:extensionData state:interface ;");
    }
    if has_ui {
        let _ = writeln!(out, "    ui:ui <{}#ui> ;", identity.lv2_uri);
    }

    let mut ports = Vec::new();
    let mut port_idx = 0usize;

    for i in 0..dsp.meta.num_inputs {
        let name = channel_name("In", i, dsp.meta.num_inputs);
        ports.push(format!(
            "    [\n        a lv2:AudioPort, lv2:InputPort ;\n        lv2:index {port_idx} ;\n        lv2:symbol \"in_{i}\" ;\n        lv2:name {} ;\n    ]",
            ttl_str(&name)
        ));
        port_idx += 1;
    }

    for i in 0..dsp.meta.num_outputs {
        let name = channel_name("Out", i, dsp.meta.num_outputs);
        ports.push(format!(
            "    [\n        a lv2:AudioPort, lv2:OutputPort ;\n        lv2:index {port_idx} ;\n        lv2:symbol \"out_{i}\" ;\n        lv2:name {} ;\n    ]",
            ttl_str(&name)
        ));
        port_idx += 1;
    }

    let mut used_symbols = std::collections::HashSet::new();
    for p in &dsp.params {
        let base_sym = lv2_symbol(&p.name, p.index);
        let sym = if used_symbols.insert(base_sym.clone()) {
            base_sym
        } else {
            let disambig = format!("{base_sym}_{}", p.index);
            used_symbols.insert(disambig.clone());
            disambig
        };

        let mut props = Vec::new();
        if p.kind == NativeParamKind::Choice || !p.labels.is_empty() {
            props.push("lv2:enumeration");
            props.push("lv2:integer");
        } else if p.kind == NativeParamKind::Toggle
            || (p.min == 0.0 && p.max == 1.0 && (p.step - 1.0).abs() < 1e-9)
        {
            props.push("lv2:toggled");
        } else if p.step >= 1.0 && (p.step - p.step.round()).abs() < 1e-9 {
            props.push("lv2:integer");
        }
        if matches!(p.scale, NativeParamCurve::Log(_)) && p.min > 0.0 {
            props.push("pprops:logarithmic");
        }

        let mut block = String::new();
        block.push_str("    [\n        a lv2:ControlPort, lv2:InputPort ;\n");
        let _ = writeln!(block, "        lv2:index {port_idx} ;");
        let _ = writeln!(block, "        lv2:symbol \"{sym}\" ;");
        let _ = writeln!(block, "        lv2:name {} ;", ttl_str(&p.name));
        let _ = writeln!(block, "        lv2:default {} ;", ttl_num(p.default));
        let _ = writeln!(block, "        lv2:minimum {} ;", ttl_num(p.min));
        let _ = writeln!(block, "        lv2:maximum {} ;", ttl_num(p.max));
        if !props.is_empty() {
            let _ = writeln!(block, "        lv2:portProperty {} ;", props.join(", "));
        }
        for (ci, choice) in p.labels.iter().enumerate() {
            let _ = writeln!(
                block,
                "        lv2:scalePoint [ rdfs:label {} ; rdf:value {ci} ] ;",
                ttl_str(choice)
            );
        }
        block.push_str("    ]");
        ports.push(block);
        port_idx += 1;
    }

    let layout = lv2_ports(dsp);
    if let Some(midi_index) = layout.midi {
        ports.push(format!(
            "    [\n        a atom:AtomPort, lv2:InputPort ;\n        atom:bufferType atom:Sequence ;\n        atom:supports midi:MidiEvent ;\n        lv2:designation lv2:control ;\n        lv2:index {midi_index} ;\n        lv2:symbol \"midi_in\" ;\n        lv2:name \"MIDI In\" ;\n    ]"
        ));
    }

    let latency_samples = latency_from_pdc(dsp.pdc_delay);
    if let Some(latency_index) = layout.latency {
        let latency_sym = if used_symbols.insert("latency".to_string()) {
            "latency"
        } else {
            "gedk_fx_latency"
        };
        ports.push(format!(
            "    [\n        a lv2:ControlPort, lv2:OutputPort ;\n        lv2:index {latency_index} ;\n        lv2:symbol \"{latency_sym}\" ;\n        lv2:name \"Latency\" ;\n        lv2:designation lv2:latency ;\n        lv2:portProperty lv2:reportsLatency, lv2:integer ;\n        lv2:minimum 0 ;\n        lv2:maximum {latency_samples} ;\n    ]"
        ));
    }

    if !ports.is_empty() {
        out.push_str("    lv2:port\n");
        out.push_str(&ports.join(" ,\n"));
        out.push_str(" .\n");
    } else {
        out.push_str("    .\n");
    }

    if has_ui {
        out.push('\n');
        let _ = writeln!(out, "<{}#ui>", identity.lv2_uri);
        let _ = writeln!(out, "    lv2:requiredFeature ui:idleInterface ;");
        if resizable_ui {
            let _ = writeln!(out, "    lv2:extensionData ui:idleInterface, ui:resize ;");
            let _ = writeln!(
                out,
                "    lv2:optionalFeature ui:parent, ui:resize, <http://lv2plug.in/ns/ext/instance-access> ."
            );
        } else {
            let _ = writeln!(out, "    lv2:extensionData ui:idleInterface ;");
            let _ = writeln!(
                out,
                "    lv2:optionalFeature ui:parent, ui:noUserResize, <http://lv2plug.in/ns/ext/instance-access> ."
            );
        }
    }

    out
}

/// Validates an LV2 plugin URI before Turtle manifest generation.
pub fn check_lv2_uri(uri: &str) -> Result<(), String> {
    validate_lv2_uri(uri)
}

fn lv2_plugin_class(identity: &PluginIdentity) -> &'static str {
    for feat in &identity.clap_features {
        match feat.as_str() {
            "instrument" | "synthesizer" => return "lv2:InstrumentPlugin",
            "filter" => return "lv2:FilterPlugin",
            "delay" => return "lv2:DelayPlugin",
            "reverb" => return "lv2:ReverbPlugin",
            "distortion" => return "lv2:DistortionPlugin",
            "compressor" => return "lv2:CompressorPlugin",
            "equalizer" => return "lv2:EQPlugin",
            "analyzer" => return "lv2:AnalyserPlugin",
            "chorus" => return "lv2:ChorusPlugin",
            "flanger" => return "lv2:FlangerPlugin",
            "phaser" => return "lv2:PhaserPlugin",
            "utility" => return "lv2:UtilityPlugin",
            _ => {}
        }
    }
    "lv2:UtilityPlugin"
}

fn channel_name(prefix: &str, index: usize, total: usize) -> String {
    match (total, index) {
        (1, 0) => format!("{prefix} Mono"),
        (2, 0) => format!("{prefix} Left"),
        (2, 1) => format!("{prefix} Right"),
        _ => format!("{prefix} {}", index + 1),
    }
}

fn lv2_symbol(name: &str, index: usize) -> String {
    let raw = slugify(name).replace('-', "_");
    let first = raw.chars().next();
    if matches!(first, Some(c) if c.is_ascii_alphabetic() || c == '_') {
        raw
    } else {
        format!("p_{index}_{raw}")
    }
}

fn parse_lv2_version(version: &str) -> (u32, u32) {
    let mut parts = version.split('.');
    let major: u32 = parts.next().and_then(|s| s.parse().ok()).unwrap_or(0);
    let minor: u32 = parts.next().and_then(|s| s.parse().ok()).unwrap_or(1);
    let patch: u32 = parts.next().and_then(|s| s.parse().ok()).unwrap_or(0);
    // LV2 minorVersion must be even for stable releases; combine major*100 + minor when major > 0.
    let lv2_minor = if major > 0 {
        major * 100 + minor
    } else {
        minor
    };
    (lv2_minor, patch)
}

fn ttl_str(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 2);
    out.push('"');
    for ch in s.chars() {
        match ch {
            '\\' => out.push_str("\\\\"),
            '"' => out.push_str("\\\""),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

fn ttl_num(v: f64) -> String {
    if !v.is_finite() || v == 0.0 {
        return "0.0".to_string();
    }
    let s = format!("{v}");
    if s.contains(['.', 'e', 'E']) {
        s
    } else {
        format!("{s}.0")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::identity::{EffectIdentityInput, PluginIdentityOverrides, derive_plugin_identity};
    use gedk_fx_compiler::{MemoryModules, NativeDspOptions, compile_native_rust_dsp};

    #[test]
    fn lv2_ttl_emits_scale_points_toggles_integers_and_midi_port() {
        let src = r#"
import { createPlugin, select, useDsp, useParam } from "gedk/std";

function ComboTest() {
  const mode = useParam({
    id: "mode",
    name: "Mode",
    choices: ["Clean", "Warm"],
    default: 0,
  });
  const bypass = useParam({
    id: "bypass",
    name: "Bypass",
    default: 1,
    min: 0,
    max: 1,
    step: 1,
  });
  const freq = useParam({
    id: "freq",
    name: "Freq",
    default: 1000,
    min: 20,
    max: 20000,
    scale: "log",
  });
  const steps = useParam({
    id: "steps",
    name: "Steps",
    default: 4,
    min: 1,
    max: 8,
    step: 1,
  });
  useDsp(
    (
      input: SignalBus<2>,
      p: { mode: Signal; bypass: Signal; freq: Signal; steps: Signal },
    ): SignalBus<2> => {
      const g = select(p.bypass !== 0, 1, 0.5 + p.mode * 0.1 + p.freq * 0 + p.steps * 0);
      return input.map((x) => x * g);
    },
    { mode, bypass, freq, steps },
  );
  return null;
}

export default createPlugin(ComboTest, {
  name: "Combo Test",
  description: "Combo Test",
  inputs: ["L", "R"],
  outputs: ["L", "R"],
});
"#;
        let mut mods = MemoryModules::new();
        mods.insert("combo.gedk", src);
        let dsp = compile_native_rust_dsp("combo.gedk", &mods, &NativeDspOptions::default())
            .expect("compile native rust dsp");
        let id = derive_plugin_identity(
            &EffectIdentityInput::from_native_meta("combo", &dsp.meta),
            &PluginIdentityOverrides::default(),
        )
        .expect("identity");

        let ttl = render_lv2_plugin_ttl(&id, &dsp, true);
        assert!(ttl.contains("lv2:enumeration, lv2:integer"), "{ttl}");
        assert!(
            ttl.contains("lv2:scalePoint [ rdfs:label \"Clean\" ; rdf:value 0 ]"),
            "{ttl}"
        );
        assert!(
            ttl.contains("lv2:scalePoint [ rdfs:label \"Warm\" ; rdf:value 1 ]"),
            "{ttl}"
        );
        assert!(ttl.contains("lv2:toggled"), "{ttl}");
        assert!(ttl.contains("pprops:logarithmic"), "{ttl}");
        assert!(ttl.contains("lv2:portProperty lv2:integer"), "{ttl}");
        assert!(
            ttl.contains("ui:ui <https://gedk.dev/plugins/combo#ui>"),
            "{ttl}"
        );
        assert!(
            ttl.contains("<http://lv2plug.in/ns/ext/instance-access>"),
            "{ttl}"
        );
    }

    #[test]
    fn lv2_ttl_emits_reports_latency_port_when_pdc_delay_is_positive() {
        let src = r#"
import { createPlugin, useDsp } from "gedk/std";

function Delayed() {
  useDsp((input: SignalBus<2>) => ({
    output: input,
    report: { latencySamples: 128 },
  }));
  return null;
}

export default createPlugin(Delayed, {
  name: "Delayed",
  description: "Delayed",
  inputs: ["L", "R"],
  outputs: ["L", "R"],
});
"#;
        let mut mods = MemoryModules::new();
        mods.insert("delayed.gedk", src);
        let dsp = compile_native_rust_dsp("delayed.gedk", &mods, &NativeDspOptions::default())
            .expect("compile native rust dsp");
        let id = derive_plugin_identity(
            &EffectIdentityInput::from_native_meta("delayed", &dsp.meta),
            &PluginIdentityOverrides::default(),
        )
        .expect("identity");
        let ttl = render_lv2_plugin_ttl(&id, &dsp, false);
        assert!(ttl.contains("lv2:ControlPort, lv2:OutputPort"), "{ttl}");
        assert!(ttl.contains("lv2:reportsLatency"), "{ttl}");
        assert!(ttl.contains("lv2:designation lv2:latency"), "{ttl}");
        assert!(ttl.contains("lv2:maximum 128"), "{ttl}");
        assert!(check_lv2_uri("https://gedk.dev/plugins/delayed").is_ok());
        assert!(check_lv2_uri("https://gedk.dev/<bad>").is_err());
    }

    #[test]
    fn lv2_ttl_distinguishes_resizable_and_fixed_ui() {
        let src = r#"
import { createPlugin, useDsp } from "gedk/std";

function GridUi() {
  useDsp((input: SignalBus<2>): SignalBus<2> => input);
  return null;
}

export default createPlugin(GridUi, {
  name: "Grid UI",
  description: "Grid UI",
  inputs: ["L", "R"],
  outputs: ["L", "R"],
});
"#;
        let mut mods = MemoryModules::new();
        mods.insert("grid.gedk", src);
        let dsp = compile_native_rust_dsp("grid.gedk", &mods, &NativeDspOptions::default())
            .expect("compile native rust dsp");
        let id = derive_plugin_identity(
            &EffectIdentityInput::from_native_meta("grid", &dsp.meta),
            &PluginIdentityOverrides::default(),
        )
        .expect("identity");

        let resizable = render_lv2_plugin_ttl_with_options(&id, &dsp, true, false, true);
        assert!(
            resizable.contains("lv2:extensionData state:interface ;"),
            "{resizable}"
        );
        assert!(
            resizable.contains("lv2:extensionData ui:idleInterface, ui:resize ;"),
            "{resizable}"
        );
        assert!(resizable.contains("ui:resize"), "{resizable}");
        assert!(!resizable.contains("ui:noUserResize"), "{resizable}");

        let fixed = render_lv2_plugin_ttl_with_options(&id, &dsp, true, false, false);
        assert!(
            !fixed.contains("lv2:extensionData state:interface ;"),
            "{fixed}"
        );
        assert!(
            fixed.contains("lv2:extensionData ui:idleInterface ;"),
            "{fixed}"
        );
        assert!(fixed.contains("ui:noUserResize"), "{fixed}");
    }
}
