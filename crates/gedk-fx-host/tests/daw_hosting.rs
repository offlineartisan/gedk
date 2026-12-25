mod common;

use std::sync::{Arc, Mutex};

use common::{assert_audio_close, build_request, examples_dir, stereo_signal};
use gedk_fx_compiler::FsModules;
use gedk_fx_host::session::{HostSession, ParamGestureRequest};
use gedk_fx_host::{
    AudioPortInfo, DriverMode, HostError, HostEvent, HostGraph, LoadedPlugin, MultiBusProcessor,
    ParamGestureKind, PluginFormat, PluginOutEvent, SignalSource, TransportInfo, WindowApi,
};
use gedk_fx_plugin::{PluginFormat as BuildFormat, build_plugin};

struct SidechainDucker {
    in_buses: Vec<AudioPortInfo>,
    out_buses: Vec<AudioPortInfo>,
    seen_transports: Arc<Mutex<Vec<TransportInfo>>>,
}

impl SidechainDucker {
    fn new(seen_transports: Arc<Mutex<Vec<TransportInfo>>>) -> Self {
        Self {
            in_buses: vec![
                AudioPortInfo {
                    index: 0,
                    name: "Main".into(),
                    channel_count: 2,
                    is_main: true,
                },
                AudioPortInfo {
                    index: 1,
                    name: "Sidechain".into(),
                    channel_count: 2,
                    is_main: false,
                },
            ],
            out_buses: vec![AudioPortInfo {
                index: 0,
                name: "Main Out".into(),
                channel_count: 2,
                is_main: true,
            }],
            seen_transports,
        }
    }
}

impl MultiBusProcessor for SidechainDucker {
    fn input_buses(&self) -> &[AudioPortInfo] {
        &self.in_buses
    }

    fn output_buses(&self) -> &[AudioPortInfo] {
        &self.out_buses
    }

    fn process_buses(
        &mut self,
        inputs: &[&[&[f32]]],
        outputs: &mut [&mut [&mut [f32]]],
        frames: usize,
        _in_events: &[HostEvent],
        _out_events: &mut [PluginOutEvent],
        transport: Option<&TransportInfo>,
    ) -> Result<usize, HostError> {
        if let Some(t) = transport {
            self.seen_transports.lock().unwrap().push(*t);
        }
        let main = inputs.first().copied().unwrap_or(&[]);
        let sc = inputs.get(1).copied().unwrap_or(&[]);
        let Some(out) = outputs.first_mut() else {
            return Ok(0);
        };
        for ch in 0..out.len() {
            for i in 0..frames {
                let m = main.get(ch).and_then(|s| s.get(i)).copied().unwrap_or(0.0);
                let key = sc
                    .get(ch)
                    .and_then(|s| s.get(i))
                    .copied()
                    .unwrap_or(0.0)
                    .abs();
                let duck = (1.0 - key).clamp(0.0, 1.0);
                out[ch][i] = m * duck;
            }
        }
        Ok(0)
    }
}

struct ConstantBusSource {
    value: f32,
    out_buses: Vec<AudioPortInfo>,
}

impl ConstantBusSource {
    fn new(value: f32) -> Self {
        Self {
            value,
            out_buses: vec![AudioPortInfo {
                index: 0,
                name: "Key Out".into(),
                channel_count: 2,
                is_main: true,
            }],
        }
    }
}

impl MultiBusProcessor for ConstantBusSource {
    fn input_buses(&self) -> &[AudioPortInfo] {
        &[]
    }

    fn output_buses(&self) -> &[AudioPortInfo] {
        &self.out_buses
    }

    fn process_buses(
        &mut self,
        _inputs: &[&[&[f32]]],
        outputs: &mut [&mut [&mut [f32]]],
        frames: usize,
        _in_events: &[HostEvent],
        _out_events: &mut [PluginOutEvent],
        _transport: Option<&TransportInfo>,
    ) -> Result<usize, HostError> {
        if let Some(out) = outputs.first_mut() {
            for ch in out.iter_mut() {
                ch[..frames].fill(self.value);
            }
        }
        Ok(0)
    }
}

#[test]
fn host_graph_routes_sidechain_taps_advances_transport_and_rejects_cycles() {
    let seen = Arc::new(Mutex::new(Vec::new()));
    let mut graph = HostGraph::new(48_000.0, 256);
    let key_node = graph.add_node(Box::new(ConstantBusSource::new(0.75)));
    let ducker_node = graph.add_node(Box::new(SidechainDucker::new(seen.clone())));

    graph
        .set_graph_input(ducker_node, 0)
        .expect("set graph input");
    graph
        .connect_sidechain(key_node, 0, ducker_node, 1)
        .expect("connect sidechain");
    graph
        .set_graph_output(ducker_node, 0)
        .expect("set graph output");

    // Cycle check: connecting ducker back to itself must fail.
    assert!(graph.connect(ducker_node, 0, ducker_node, 0).is_err());

    graph.set_transport(TransportInfo {
        tempo: 120.0,
        playing: true,
        recording: false,
        looping: false,
        position_samples: 0,
        position_seconds: 0.0,
        beat_position: 0.0,
        bar_start_beat: 0.0,
        time_sig_num: 4,
        time_sig_denom: 4,
        loop_start_beats: 0.0,
        loop_end_beats: 8.0,
    });

    let in_l = vec![0.8f32; 240];
    let in_r = vec![-0.4f32; 240];
    let mut out_l = vec![0.0f32; 240];
    let mut out_r = vec![0.0f32; 240];

    graph
        .process_block(&[&in_l, &in_r], &mut [&mut out_l, &mut out_r], 240)
        .expect("process block 1");
    // 0.8 * (1 - 0.75) = 0.2, -0.4 * 0.25 = -0.1
    assert!((out_l[0] - 0.2).abs() < 1e-6, "got {}", out_l[0]);
    assert!((out_r[0] + 0.1).abs() < 1e-6, "got {}", out_r[0]);

    graph
        .process_block(&[&in_l, &in_r], &mut [&mut out_l, &mut out_r], 240)
        .expect("process block 2");

    let recorded = seen.lock().unwrap();
    assert_eq!(recorded.len(), 2);
    assert_eq!(recorded[0].position_samples, 0);
    assert_eq!(recorded[1].position_samples, 240);
    // 240 samples at 48 kHz = 0.005 s; at 120 BPM (2 beats/s) = 0.01 beats.
    assert!((recorded[1].beat_position - 0.01).abs() < 1e-6);
}

#[test]
fn host_graph_chains_multiple_real_clap_and_vst3_plugins_with_transport() {
    const CLAP_STAGE_SRC: &str = r#"
import { bus, createPlugin, useDsp } from "gedk/std";

function ClapStage() {
  useDsp(
    (input: SignalBus<2>): SignalBus<2> =>
      bus(input[0] * 0.5 + 0.125, -input[1] * 0.75),
  );
  return null;
}

export default createPlugin(ClapStage, {
  name: "CLAP Chain Stage",
  description: "CLAP Chain Stage",
  inputs: ["L", "R"],
  outputs: ["L", "R"],
});
"#;

    const VST3_STAGE_SRC: &str = r#"
import { bus, createPlugin, useDsp, useParam } from "gedk/std";

function Vst3Stage() {
  const gain = useParam({
    id: "gain",
    name: "Gain",
    default: 2.0,
    min: 0.0,
    max: 4.0,
    step: 0.01,
  });

  useDsp(
    (input: SignalBus<2>, p: { gain: Signal }): SignalBus<2> =>
      bus(input[0] * p.gain - 0.1, input[1] * 0.5 + 0.25),
    { gain },
  );
  return null;
}

export default createPlugin(Vst3Stage, {
  name: "VST3 Chain Stage",
  description: "VST3 Chain Stage",
  inputs: ["L", "R"],
  outputs: ["L", "R"],
});
"#;

    let src_dir = tempfile::tempdir().expect("src tempdir");
    std::fs::write(src_dir.path().join("clap_stage.gedk"), CLAP_STAGE_SRC).unwrap();
    std::fs::write(src_dir.path().join("vst3_stage.gedk"), VST3_STAGE_SRC).unwrap();
    let modules = FsModules::new(src_dir.path());
    let out_dir = tempfile::tempdir().expect("out tempdir");

    let stage1 = build_plugin(
        &build_request("clap_stage.gedk", out_dir.path(), vec![BuildFormat::Clap]),
        &modules,
    )
    .expect("build clap_stage CLAP");
    let stage2 = build_plugin(
        &build_request("vst3_stage.gedk", out_dir.path(), vec![BuildFormat::Clap]),
        &modules,
    )
    .expect("build second stage CLAP");

    let clap_plugin = LoadedPlugin::load(stage1.artifact(BuildFormat::Clap).unwrap()).unwrap();
    let second_plugin = LoadedPlugin::load(stage2.artifact(BuildFormat::Clap).unwrap()).unwrap();

    let mut graph = HostGraph::new(48_000.0, 256);
    let n1 = graph.add_plugin(clap_plugin).expect("add stage 1");
    let n2 = graph.add_plugin(second_plugin).expect("add stage 2");
    assert_eq!(graph.node_count(), 2);

    graph.set_graph_input(n1, 0).unwrap();
    graph.connect(n1, 0, n2, 0).unwrap();
    graph.set_graph_output(n2, 0).unwrap();

    let transport = TransportInfo {
        tempo: 128.0,
        playing: true,
        recording: false,
        looping: true,
        position_samples: 48_000,
        position_seconds: 1.0,
        beat_position: 2.0,
        bar_start_beat: 0.0,
        time_sig_num: 4,
        time_sig_denom: 4,
        loop_start_beats: 0.0,
        loop_end_beats: 16.0,
    };
    graph.set_transport(transport);

    let sig = stereo_signal(256);
    let mut out_l = vec![0.0f32; 256];
    let mut out_r = vec![0.0f32; 256];
    graph
        .process_block(&[&sig[0], &sig[1]], &mut [&mut out_l, &mut out_r], 256)
        .expect("process CLAP -> VST3 chain");

    let expected_l: Vec<f64> = sig[0]
        .iter()
        .map(|&x| (f64::from(x) * 0.5 + 0.125) * 2.0 - 0.1)
        .collect();
    let expected_r: Vec<f64> = sig[1]
        .iter()
        .map(|&x| (-f64::from(x) * 0.75) * 0.5 + 0.25)
        .collect();
    assert_audio_close(
        &[expected_l, expected_r],
        &[out_l, out_r],
        1e-4,
        "CLAP -> VST3 composed output",
    );

    let after = graph.transport();
    assert_eq!(after.position_samples, 48_000 + 256);
    let expected_beat = 2.0 + (256.0 / 48_000.0) * (128.0 / 60.0);
    assert!(
        (after.beat_position - expected_beat).abs() < 1e-6,
        "expected beat_position ~{expected_beat}, got {}",
        after.beat_position
    );
}

#[test]
fn session_param_gesture_updates_clap_gain_and_processor_output() {
    const GAIN_SRC: &str = r#"
import { createPlugin, useDsp, useParam } from "gedk/std";

function GestureGain() {
  const gain = useParam({
    id: "gain",
    name: "Gain",
    default: 1.0,
    min: 0.0,
    max: 2.0,
    step: 0.01,
  });

  useDsp(
    (input: SignalBus<2>, p: { gain: Signal }): SignalBus<2> =>
      input.map((x) => x * p.gain),
    { gain },
  );
  return null;
}

export default createPlugin(GestureGain, {
  name: "CLAP Gesture Gain",
  description: "CLAP Gesture Gain",
  inputs: ["L", "R"],
  outputs: ["L", "R"],
});
"#;

    let src_dir = tempfile::tempdir().expect("src tempdir");
    std::fs::write(src_dir.path().join("gesture_gain.gedk"), GAIN_SRC).unwrap();
    let modules = FsModules::new(src_dir.path());
    let out_dir = tempfile::tempdir().expect("out tempdir");
    let built = build_plugin(
        &build_request("gesture_gain.gedk", out_dir.path(), vec![BuildFormat::Clap]),
        &modules,
    )
    .expect("build gesture gain CLAP");

    let mut session = HostSession::new(DriverMode::Dummy, 48_000.0, 256).expect("host session");
    let info = session
        .load_plugin(
            built.artifact(BuildFormat::Clap).unwrap(),
            Some(PluginFormat::Clap),
        )
        .expect("load CLAP in session");
    let gain_param = info
        .parameters
        .iter()
        .find(|p| p.info.name == "Gain")
        .expect("Gain parameter present");
    let param_id = gain_param.info.id;
    // GEDK exposes a normalized host parameter for this linear 0..2 gain.
    const UNITY: f64 = 1.0 / 2.0;
    const HALF_GAIN: f64 = 0.5 / 2.0;
    assert!(
        (gain_param.value - UNITY).abs() < 1e-3,
        "initial normalized Gain should be ~0.5, got {}",
        gain_param.value
    );

    session.set_signal(SignalSource::LiveInput).unwrap();

    // Baseline processing at default Gain = 1.0.
    let (before, _) = session
        .step_audio(64, Some([vec![0.4f32; 64], vec![-0.2f32; 64]]))
        .expect("step audio before gesture");
    assert_audio_close(
        &[vec![0.4; 64], vec![-0.2; 64]],
        &[before.channels[0].clone(), before.channels[1].clone()],
        1e-3,
        "CLAP baseline before gesture",
    );

    // Send a parameter gesture setting Gain = 0.5.
    session
        .apply_param_gesture(ParamGestureRequest {
            kind: ParamGestureKind::Begin,
            param_id: Some(param_id),
            index: None,
            slider: None,
            value: Some(HALF_GAIN),
            plain_value: None,
            origin: Some("test".to_string()),
        })
        .expect("gesture begin");
    session
        .apply_param_gesture(ParamGestureRequest {
            kind: ParamGestureKind::Change,
            param_id: Some(param_id),
            index: None,
            slider: None,
            value: Some(HALF_GAIN),
            plain_value: None,
            origin: Some("test".to_string()),
        })
        .expect("gesture change");
    session
        .apply_param_gesture(ParamGestureRequest {
            kind: ParamGestureKind::End,
            param_id: Some(param_id),
            index: None,
            slider: None,
            value: Some(HALF_GAIN),
            plain_value: None,
            origin: Some("test".to_string()),
        })
        .expect("gesture end");

    // Observe the updated CLAP processor audio output (0.4 * 0.5 = 0.2, -0.2 * 0.5 = -0.1).
    let (after, _) = session
        .step_audio(64, Some([vec![0.4f32; 64], vec![-0.2f32; 64]]))
        .expect("step audio after gesture");
    assert_audio_close(
        &[vec![0.2; 64], vec![-0.1; 64]],
        &[after.channels[0].clone(), after.channels[1].clone()],
        1e-3,
        "CLAP processor output after gesture",
    );

    // Observe the updated parameter value.
    let updated_info = session.plugin_info().expect("plugin info after gesture");
    let updated_param = updated_info
        .parameters
        .iter()
        .find(|p| p.info.id == param_id)
        .expect("Gain parameter after gesture");
    assert!(
        (updated_param.value - HALF_GAIN).abs() < 1e-3,
        "normalized CLAP parameter should be ~0.25, got {}",
        updated_param.value
    );
}

#[test]
fn real_clap_plugins_expose_editors_and_process_buses_with_transport() {
    let modules = FsModules::new(examples_dir());
    let out_dir = tempfile::tempdir().expect("tempdir");
    let built = build_plugin(
        &build_request("gain_panel.gedk", out_dir.path(), vec![BuildFormat::Clap]),
        &modules,
    )
    .expect("build gain_panel CLAP");

    let api = WindowApi::platform_default();
    let transport = TransportInfo {
        tempo: 140.0,
        playing: true,
        recording: true,
        looping: true,
        position_samples: 96_000,
        position_seconds: 2.0,
        beat_position: 4.0,
        bar_start_beat: 4.0,
        time_sig_num: 3,
        time_sig_denom: 4,
        loop_start_beats: 0.0,
        loop_end_beats: 12.0,
    };

    for format in [BuildFormat::Clap] {
        let mut plugin = LoadedPlugin::load(built.artifact(format).unwrap()).unwrap();
        assert!(
            plugin.has_editor(),
            "{format:?} gain_panel must report an editor"
        );
        assert!(
            plugin.supports_editor_api(api),
            "{format:?} gain_panel must support platform API {api:?}"
        );

        let editor = plugin.open_editor(api).expect("open editor");
        let sz = editor.size().expect("editor size");
        assert!(
            sz.width > 0 && sz.height > 0,
            "{format:?} invalid editor size: {sz:?}"
        );
        drop(editor);

        plugin.activate(48_000.0, 256).expect("activate");
        let sig = stereo_signal(256);
        let in_bus: [&[f32]; 2] = [&sig[0], &sig[1]];
        let mut out_l = vec![0.0f32; 256];
        let mut out_r = vec![0.0f32; 256];
        let mut out_bus: [&mut [f32]; 2] = [&mut out_l, &mut out_r];
        let mut out_events = [PluginOutEvent::default(); 16];

        plugin
            .process_buses(
                &[&in_bus],
                &mut [&mut out_bus],
                256,
                &[],
                &mut out_events,
                Some(&transport),
            )
            .expect("process_buses with transport");
        let peak = out_l.iter().fold(0.0f32, |a, &b| a.max(b.abs()));
        assert!(
            peak > 0.05,
            "{format:?} expected non-silent output, got {peak}"
        );
    }
}
