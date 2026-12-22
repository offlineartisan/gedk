//! End-to-end integration tests verifying IFC-26 stable parameter slot allocation,
//! Algorithm 1 clamped value preservation across structural hot-swaps, capacity truncation,
//! and 3-tier Effect/Instrument classification through `HostSession`.

mod common;

use common::{MIDI_SYNTH_SRC, build_request};
use gedk_fx_compiler::MemoryModules;
use gedk_fx_host::session::ParamGestureRequest;
use gedk_fx_host::{DriverMode, HostSession, ParamGestureKind};
use gedk_fx_plugin::{PluginFormat as BuildFormat, build_plugin};
use gedk_fx_spec::slots::{DEFAULT_STABLE_SLOTS, PluginCategory, SlotReconcileReport};

const V1_GAIN_PAN_SRC: &str = r#"
import { bus, createPlugin, useDsp, useParam } from "gedk/std";

function SlotTestV1() {
  const gain = useParam({
    id: "gain",
    name: "Gain",
    min: 0,
    max: 2,
    default: 1,
  });
  const pan = useParam({
    id: "pan",
    name: "Pan",
    min: -1,
    max: 1,
    default: 0,
  });

  useDsp(
    (input: SignalBus<2>, p: { gain: Signal; pan: Signal }): SignalBus<2> =>
      bus(input[0] * p.gain * (1 - p.pan * 0.5), input[1] * p.gain * (1 + p.pan * 0.5)),
    { gain, pan },
  );
  return null;
}

export default createPlugin(SlotTestV1, {
  name: "Slot Test Effect",
  description: "Slot Test Effect v1",
  inputs: ["L", "R"],
  outputs: ["L", "R"],
});
"#;

const V2_REORDER_TIGHT_GAIN_SRC: &str = r#"
import { bus, createPlugin, useDsp, useParam } from "gedk/std";

function SlotTestV2() {
  const pan = useParam({
    id: "pan",
    name: "Pan",
    min: -1,
    max: 1,
    default: 0,
  });
  const gain = useParam({
    id: "gain",
    name: "Gain",
    min: 0,
    max: 1.2,
    default: 1,
  });

  useDsp(
    (input: SignalBus<2>, p: { pan: Signal; gain: Signal }): SignalBus<2> =>
      bus(input[0] * p.gain * (1 - p.pan * 0.5), input[1] * p.gain * (1 + p.pan * 0.5)),
    { pan, gain },
  );
  return null;
}

export default createPlugin(SlotTestV2, {
  name: "Slot Test Effect",
  description: "Slot Test Effect v2",
  inputs: ["L", "R"],
  outputs: ["L", "R"],
});
"#;

const V3_INSERT_CUTOFF_DELETE_PAN_SRC: &str = r#"
import { bus, createPlugin, useDsp, useParam } from "gedk/std";

function SlotTestV3() {
  const cutoff = useParam({
    id: "cutoff",
    name: "Cutoff",
    min: 20,
    max: 20000,
    default: 2000,
    scale: "log",
  });
  const gain = useParam({
    id: "gain",
    name: "Gain",
    min: 0,
    max: 2,
    default: 1,
  });

  useDsp(
    (input: SignalBus<2>, p: { cutoff: Signal; gain: Signal }): SignalBus<2> => {
      const atten = p.cutoff / 20000;
      return bus(input[0] * p.gain * atten, input[1] * p.gain * atten);
    },
    { cutoff, gain },
  );
  return null;
}

export default createPlugin(SlotTestV3, {
  name: "Slot Test Effect",
  description: "Slot Test Effect v3",
  inputs: ["L", "R"],
  outputs: ["L", "R"],
});
"#;

const V4_RENAME_CUTOFF_SRC: &str = r#"
import { bus, createPlugin, useDsp, useParam } from "gedk/std";

function SlotTestV4() {
  const lpfFreq = useParam({
    id: "lpf_freq",
    name: "LPF Freq",
    min: 20,
    max: 20000,
    default: 1500,
    scale: "log",
  });
  const gain = useParam({
    id: "gain",
    name: "Gain",
    min: 0,
    max: 2,
    default: 1,
  });

  useDsp(
    (input: SignalBus<2>, p: { lpfFreq: Signal; gain: Signal }): SignalBus<2> => {
      const atten = p.lpfFreq / 20000;
      return bus(input[0] * p.gain * atten, input[1] * p.gain * atten);
    },
    { lpfFreq, gain },
  );
  return null;
}

export default createPlugin(SlotTestV4, {
  name: "Slot Test Effect",
  description: "Slot Test Effect v4",
  inputs: ["L", "R"],
  outputs: ["L", "R"],
});
"#;

const FIVE_PARAM_SRC: &str = r#"
import { bus, createPlugin, useDsp, useParam } from "gedk/std";

function FiveParams() {
  const p0 = useParam({ id: "p0", name: "P0", min: 0, max: 1, default: 0.1 });
  const p1 = useParam({ id: "p1", name: "P1", min: 0, max: 1, default: 0.2 });
  const p2 = useParam({ id: "p2", name: "P2", min: 0, max: 1, default: 0.3 });
  const p3 = useParam({ id: "p3", name: "P3", min: 0, max: 1, default: 0.4 });
  const p4 = useParam({ id: "p4", name: "P4", min: 0, max: 1, default: 0.5 });

  useDsp(
    (
      input: SignalBus<2>,
      p: { p0: Signal; p1: Signal; p2: Signal; p3: Signal; p4: Signal },
    ): SignalBus<2> => {
      const g = (p.p0 + p.p1 + p.p2 + p.p3 + p.p4) * 0.2;
      return bus(input[0] * g, input[1] * g);
    },
    { p0, p1, p2, p3, p4 },
  );
  return null;
}

export default createPlugin(FiveParams, {
  name: "Five Params Utility",
  description: "Five parameters for truncation tests",
  inputs: ["L", "R"],
  outputs: ["L", "R"],
});
"#;

const NO_TELEMETRY_V1_SRC: &str = r#"
import { bus, createPlugin, useDsp, useParam } from "gedk/std";

function NoTeleV1() {
  const gain = useParam({
    id: "gain",
    name: "Gain",
    min: 0,
    max: 2,
    default: 1,
  });
  const mode = useParam({
    id: "mode",
    name: "Mode",
    choices: ["A", "B", "C", "D"],
    default: 0,
  });

  useDsp(
    (input: SignalBus<2>, p: { gain: Signal; mode: Signal }): SignalBus<2> => {
      const scale = p.gain * (0.25 + 0.25 * p.mode);
      return bus(input[0] * scale, input[1] * scale);
    },
    { gain, mode },
  );
  return null;
}

export default createPlugin(NoTeleV1, {
  name: "No Telemetry Effect",
  description: "No telemetry v1",
  inputs: ["L", "R"],
  outputs: ["L", "R"],
});
"#;

const NO_TELEMETRY_V2_SRC: &str = r#"
import { bus, createPlugin, useDsp, useParam } from "gedk/std";

function NoTeleV2() {
  const mode = useParam({
    id: "mode",
    name: "Mode",
    choices: ["A", "B"],
    default: 0,
  });
  const gain = useParam({
    id: "gain",
    name: "Gain",
    min: 0,
    max: 1.2,
    default: 1,
  });

  useDsp(
    (input: SignalBus<2>, p: { mode: Signal; gain: Signal }): SignalBus<2> => {
      const scale = p.gain * (0.5 + 0.5 * p.mode);
      return bus(input[0] * scale, input[1] * scale);
    },
    { mode, gain },
  );
  return null;
}

export default createPlugin(NoTeleV2, {
  name: "No Telemetry Effect",
  description: "No telemetry v2",
  inputs: ["L", "R"],
  outputs: ["L", "R"],
});
"#;

fn build_clap_from_src(
    entry: &str,
    src: &str,
    out_dir: &std::path::Path,
    enable_dev_telemetry: bool,
) -> std::path::PathBuf {
    let mut mem = MemoryModules::new();
    mem.insert(entry, src);
    let mut req = build_request(entry, out_dir, vec![BuildFormat::Clap]);
    req.enable_dev_telemetry = enable_dev_telemetry;
    let built = build_plugin(&req, &mem).expect("build test CLAP plug-in");
    built
        .artifact(BuildFormat::Clap)
        .expect("clap artifact")
        .to_path_buf()
}

#[test]
fn host_session_hot_swap_preserves_stable_slots_clamps_bounds_and_resets_renames() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let v1_dir = tmp.path().join("v1");
    let v2_dir = tmp.path().join("v2");
    let v3_dir = tmp.path().join("v3");
    let v4_dir = tmp.path().join("v4");

    let v1_clap = build_clap_from_src("slot_v1.gedk", V1_GAIN_PAN_SRC, &v1_dir, true);
    let v2_clap = build_clap_from_src("slot_v2.gedk", V2_REORDER_TIGHT_GAIN_SRC, &v2_dir, true);
    let v3_clap =
        build_clap_from_src("slot_v3.gedk", V3_INSERT_CUTOFF_DELETE_PAN_SRC, &v3_dir, true);
    let v4_clap = build_clap_from_src("slot_v4.gedk", V4_RENAME_CUTOFF_SRC, &v4_dir, true);

    let mut session = HostSession::new(DriverMode::Dummy, 48_000.0, 256).expect("host session");
    session.set_stable_slot_capacity(DEFAULT_STABLE_SLOTS);
    assert_eq!(session.stable_slots().capacity(), DEFAULT_STABLE_SLOTS);
    assert!(session.stable_slots().is_empty());

    // Initial load: [Gain (idx 0), Pan (idx 1)] -> slots 0 and 1.
    let info_v1 = session.load_plugin(&v1_clap, None).expect("load v1");
    assert_eq!(info_v1.parameters.len(), 2);
    assert_eq!(session.active_plugin_category(), Some(PluginCategory::Effect));
    assert_eq!(
        session.last_slot_reconcile_report(),
        Some(SlotReconcileReport {
            preserved_slots: 0,
            newly_bound_slots: 2,
            vacated_slots: 0,
            truncated_count: 0,
        })
    );
    assert_eq!(session.stable_slots().get(0).unwrap().address, "Gain");
    assert_eq!(session.stable_slots().get(0).unwrap().param_index, 0);
    assert_eq!(session.stable_slots().get(1).unwrap().address, "Pan");
    assert_eq!(session.stable_slots().get(1).unwrap().param_index, 1);

    // User sets Gain = 1.8 and Pan = -0.5.
    session
        .apply_param_gesture(ParamGestureRequest {
            kind: ParamGestureKind::Change,
            param_id: Some(info_v1.parameters[0].info.id),
            index: None,
            slider: None,
            value: None,
            plain_value: Some(1.8),
            origin: Some("test".into()),
        })
        .expect("set gain 1.8");
    session
        .apply_param_gesture(ParamGestureRequest {
            kind: ParamGestureKind::Change,
            param_id: Some(info_v1.parameters[1].info.id),
            index: None,
            slider: None,
            value: None,
            plain_value: Some(-0.5),
            origin: Some("test".into()),
        })
        .expect("set pan -0.5");

    // Hot-swap to v2: reordered [Pan, Gain] and tightened Gain max to 1.2!
    let info_v2 = session.hot_swap_plugin(&v2_clap, None).expect("hot-swap v2");
    assert_eq!(
        session.last_slot_reconcile_report(),
        Some(SlotReconcileReport {
            preserved_slots: 2,
            newly_bound_slots: 0,
            vacated_slots: 0,
            truncated_count: 0,
        })
    );
    assert!(session.stable_slots().is_injective());
    // Immutable slots: Gain stays in slot 0 (now param_index 1), Pan stays in slot 1 (param_index 0).
    let slot0_v2 = session.stable_slots().get(0).unwrap();
    let slot1_v2 = session.stable_slots().get(1).unwrap();
    assert_eq!(slot0_v2.address, "Gain");
    assert_eq!(slot0_v2.param_index, 1);
    assert_eq!(slot1_v2.address, "Pan");
    assert_eq!(slot1_v2.param_index, 0);

    let pan_v2 = &info_v2.parameters[0];
    let gain_v2 = &info_v2.parameters[1];
    assert_eq!(pan_v2.info.name, "Pan");
    assert_eq!(gain_v2.info.name, "Gain");
    assert!(
        (pan_v2.plain_value.unwrap() - (-0.5)).abs() < 1e-4,
        "Pan must be preserved at -0.5, got {:?}",
        pan_v2.plain_value
    );
    assert!(
        (gain_v2.plain_value.unwrap() - 1.2).abs() < 1e-4,
        "Gain must clamp from 1.8 -> 1.2, got {:?}",
        gain_v2.plain_value
    );
    assert!(gain_v2.value >= gain_v2.info.min_value && gain_v2.value <= gain_v2.info.max_value);

    // Hot-swap to v3: insert Cutoff before Gain, delete Pan -> slot 1 reused by Cutoff!
    let info_v3 = session.hot_swap_plugin(&v3_clap, None).expect("hot-swap v3");
    assert_eq!(
        session.last_slot_reconcile_report(),
        Some(SlotReconcileReport {
            preserved_slots: 1,
            newly_bound_slots: 1,
            vacated_slots: 1,
            truncated_count: 0,
        })
    );
    assert!(session.stable_slots().is_injective());
    assert_eq!(session.stable_slots().get(0).unwrap().address, "Gain");
    assert_eq!(session.stable_slots().get(0).unwrap().param_index, 1);
    assert_eq!(session.stable_slots().get(1).unwrap().address, "Cutoff");
    assert_eq!(session.stable_slots().get(1).unwrap().param_index, 0);
    assert!(
        (info_v3.parameters[0].plain_value.unwrap() - 2000.0).abs() < 1e-2,
        "New Cutoff must initialize to default 2000, got {:?}",
        info_v3.parameters[0].plain_value
    );
    assert!(
        (info_v3.parameters[1].plain_value.unwrap() - 1.2).abs() < 1e-4,
        "Gain must stay preserved at 1.2, got {:?}",
        info_v3.parameters[1].plain_value
    );

    // Tweak Cutoff to 4500 Hz, then hot-swap to v4 where Cutoff is renamed to "LPF Freq" (default 1500).
    session
        .apply_param_gesture(ParamGestureRequest {
            kind: ParamGestureKind::Change,
            param_id: Some(info_v3.parameters[0].info.id),
            index: None,
            slider: None,
            value: None,
            plain_value: Some(4500.0),
            origin: Some("test".into()),
        })
        .expect("set cutoff 4500");

    let info_v4 = session.hot_swap_plugin(&v4_clap, None).expect("hot-swap v4");
    assert_eq!(
        session.last_slot_reconcile_report(),
        Some(SlotReconcileReport {
            preserved_slots: 1,
            newly_bound_slots: 1,
            vacated_slots: 1,
            truncated_count: 0,
        })
    );
    assert_eq!(session.stable_slots().get(0).unwrap().address, "Gain");
    assert_eq!(session.stable_slots().get(0).unwrap().param_index, 1);
    assert_eq!(session.stable_slots().get(1).unwrap().address, "LPF Freq");
    assert_eq!(session.stable_slots().get(1).unwrap().param_index, 0);
    assert!(
        (info_v4.parameters[0].plain_value.unwrap() - 1500.0).abs() < 1e-2,
        "Renamed LPF Freq must reset to default 1500 (not inherit Cutoff 4500), got {:?}",
        info_v4.parameters[0].plain_value
    );
    assert!(
        (info_v4.parameters[1].plain_value.unwrap() - 1.2).abs() < 1e-4,
        "Gain must remain 1.2 after rename of sibling, got {:?}",
        info_v4.parameters[1].plain_value
    );

    // Unload clears all bindings while preserving configured capacity.
    session.unload_plugin().expect("unload plugin");
    assert!(session.stable_slots().is_empty());
    assert_eq!(session.stable_slots().capacity(), DEFAULT_STABLE_SLOTS);
    assert_eq!(session.last_slot_reconcile_report(), None);
    assert_eq!(session.active_plugin_category(), None);
}

#[test]
fn host_session_stable_slot_capacity_truncation_and_resize() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let clap_path = build_clap_from_src("five_params.gedk", FIVE_PARAM_SRC, tmp.path(), false);

    let mut session = HostSession::new(DriverMode::Dummy, 48_000.0, 256).expect("host session");
    session.set_stable_slot_capacity(3);

    session.load_plugin(&clap_path, None).expect("load 5-param");
    assert_eq!(session.stable_slots().capacity(), 3);
    assert_eq!(session.stable_slots().occupied_count(), 3);
    assert!(session.stable_slots().is_full());
    assert_eq!(
        session.last_slot_reconcile_report(),
        Some(SlotReconcileReport {
            preserved_slots: 0,
            newly_bound_slots: 3,
            vacated_slots: 0,
            truncated_count: 2,
        })
    );
    assert_eq!(session.stable_slots().get(0).unwrap().address, "P0");
    assert_eq!(session.stable_slots().get(1).unwrap().address, "P1");
    assert_eq!(session.stable_slots().get(2).unwrap().address, "P2");

    // Growing capacity while active preserves existing slots and binds previously truncated params.
    session.set_stable_slot_capacity(5);
    assert_eq!(session.stable_slots().capacity(), 5);
    assert_eq!(session.stable_slots().occupied_count(), 5);
    assert_eq!(
        session.last_slot_reconcile_report(),
        Some(SlotReconcileReport {
            preserved_slots: 3,
            newly_bound_slots: 2,
            vacated_slots: 0,
            truncated_count: 0,
        })
    );
    assert_eq!(session.stable_slots().get(3).unwrap().address, "P3");
    assert_eq!(session.stable_slots().get(4).unwrap().address, "P4");

    // Shrinking capacity deterministically truncates tail slots.
    session.set_stable_slot_capacity(2);
    assert_eq!(session.stable_slots().capacity(), 2);
    assert_eq!(session.stable_slots().occupied_count(), 2);
    assert_eq!(
        session.last_slot_reconcile_report(),
        Some(SlotReconcileReport {
            preserved_slots: 2,
            newly_bound_slots: 0,
            vacated_slots: 0,
            truncated_count: 3,
        })
    );
    assert_eq!(session.stable_slots().get(0).unwrap().address, "P0");
    assert_eq!(session.stable_slots().get(1).unwrap().address, "P1");
}

#[test]
fn host_session_hot_swap_without_telemetry_clamps_bounds_and_classifies_instrument() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let v1_dir = tmp.path().join("nt_v1");
    let v2_dir = tmp.path().join("nt_v2");
    let synth_dir = tmp.path().join("synth");

    let v1_clap = build_clap_from_src("nt_v1.gedk", NO_TELEMETRY_V1_SRC, &v1_dir, false);
    let v2_clap = build_clap_from_src("nt_v2.gedk", NO_TELEMETRY_V2_SRC, &v2_dir, false);
    let synth_clap = build_clap_from_src("midi_host_synth.gedk", MIDI_SYNTH_SRC, &synth_dir, false);

    let mut session = HostSession::new(DriverMode::Dummy, 48_000.0, 256).expect("host session");
    let info_v1 = session.load_plugin(&v1_clap, None).expect("load nt_v1");
    assert_eq!(session.stable_slots().get(0).unwrap().address, "Gain");
    assert_eq!(session.stable_slots().get(1).unwrap().address, "Mode");

    // Set Gain to 1.8 (wire 0.9 on [0, 2]) and Mode to choice 3 ("D").
    session
        .apply_param_gesture(ParamGestureRequest {
            kind: ParamGestureKind::Change,
            param_id: Some(info_v1.parameters[0].info.id),
            index: None,
            slider: None,
            value: Some(0.9),
            plain_value: None,
            origin: Some("test".into()),
        })
        .expect("set gain 0.9");
    session
        .apply_param_gesture(ParamGestureRequest {
            kind: ParamGestureKind::Change,
            param_id: Some(info_v1.parameters[1].info.id),
            index: None,
            slider: None,
            value: Some(3.0),
            plain_value: None,
            origin: Some("test".into()),
        })
        .expect("set mode 3");

    // Hot-swap to v2: reordered [Mode (0..=1), Gain (0..=1.2)] without dev telemetry!
    let info_v2 = session
        .hot_swap_plugin(&v2_clap, None)
        .expect("hot-swap nt_v2");
    assert_eq!(session.stable_slots().get(0).unwrap().address, "Gain");
    assert_eq!(session.stable_slots().get(0).unwrap().param_index, 1);
    assert_eq!(session.stable_slots().get(1).unwrap().address, "Mode");
    assert_eq!(session.stable_slots().get(1).unwrap().param_index, 0);

    let mode_v2 = &info_v2.parameters[0];
    let gain_v2 = &info_v2.parameters[1];
    assert_eq!(mode_v2.info.name, "Mode");
    assert_eq!(gain_v2.info.name, "Gain");
    assert!(
        mode_v2.value >= mode_v2.info.min_value && mode_v2.value <= mode_v2.info.max_value,
        "Mode must be strictly clamped to [{}, {}], got {}",
        mode_v2.info.min_value,
        mode_v2.info.max_value,
        mode_v2.value
    );
    assert!(
        (mode_v2.value - mode_v2.info.max_value).abs() < 1e-6,
        "Mode 3 must clamp to upper bound {}, got {}",
        mode_v2.info.max_value,
        mode_v2.value
    );
    assert!(
        gain_v2.text.starts_with("1.2"),
        "Gain 1.8 must clamp to 1.2 without telemetry, got text `{}` (value {})",
        gain_v2.text,
        gain_v2.value
    );
    assert!(gain_v2.value >= gain_v2.info.min_value && gain_v2.value <= gain_v2.info.max_value);

    // Loading a zero-input MIDI synth classifies as Instrument via the 3-tier classifier.
    session
        .load_plugin(&synth_clap, None)
        .expect("load midi synth");
    assert_eq!(
        session.active_plugin_category(),
        Some(PluginCategory::Instrument)
    );
}
