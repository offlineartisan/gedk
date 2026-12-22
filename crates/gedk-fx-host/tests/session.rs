//! Seam tests for `HostSession` domain events and state transitions without HTTP/WS overhead.

mod common;

use common::{build_request, examples_dir};
use gedk_fx_compiler::FsModules;
use gedk_fx_host::session::{
    AbAction, AbSlot, AudioConfigPatch, MidiSendRequest, ParamGestureRequest,
};
use gedk_fx_host::{
    BuildDiagnostic, BuildState, BuildStatus, DiagnosticSeverity, DriverMode, HostEvent,
    HostSession, ParamGestureKind, SessionEvent,
};
use gedk_fx_plugin::{PluginFormat as BuildFormat, build_plugin};

#[test]
fn configure_audio_and_plugin_lifecycle_emit_session_events() {
    let modules = FsModules::new(examples_dir());
    let out_dir = tempfile::tempdir().expect("tempdir");
    let mut req = build_request(
        "stereo_lowpass.gedk",
        out_dir.path(),
        vec![BuildFormat::Clap],
    );
    req.enable_dev_telemetry = true;
    let built = build_plugin(&req, &modules).expect("build stereo_lowpass CLAP");
    let clap_path = built.artifact(BuildFormat::Clap).expect("clap artifact");

    let mut session = HostSession::new(DriverMode::Dummy, 48_000.0, 256).expect("host session");
    assert!(session.drain_events().is_empty());

    // Configuring audio without an active plug-in emits no plug-in swap event.
    let ov_empty = session
        .configure_audio(AudioConfigPatch {
            sample_rate: Some(44_100),
            ..Default::default()
        })
        .expect("configure audio without plugin");
    assert_eq!(ov_empty.sample_rate, 44_100.0);
    assert!(session.drain_events().is_empty());

    // Loading a plug-in emits PluginSwapped(gen=1, Some(_)) and TelemetryInvalidated.
    let loaded = session.load_plugin(clap_path, None).expect("load plugin");
    assert_eq!(loaded.generation, 1);
    let load_events = session.drain_events();
    assert!(
        matches!(
            load_events.as_slice(),
            [
                SessionEvent::PluginSwapped {
                    generation: 1,
                    plugin: Some(info),
                },
                SessionEvent::TelemetryInvalidated,
            ] if info.descriptor.stable_id == loaded.descriptor.stable_id
        ),
        "unexpected load events: {load_events:?}"
    );
    assert!(
        session.drain_events().is_empty(),
        "drain_events must clear pending events"
    );

    // Reconfiguring audio while a plug-in is loaded reloads it at the new rate and emits
    // PluginSwapped(gen=2, Some(_)) + TelemetryInvalidated.
    let ov_reloaded = session
        .configure_audio(AudioConfigPatch {
            sample_rate: Some(48_000),
            block_size: Some(512),
            ..Default::default()
        })
        .expect("configure audio with active plugin");
    assert_eq!(ov_reloaded.sample_rate, 48_000.0);
    assert_eq!(ov_reloaded.block_size, 512);
    assert_eq!(session.plugin_generation(), 2);
    let reconfig_events = session.drain_events();
    assert!(
        matches!(
            reconfig_events.as_slice(),
            [
                SessionEvent::PluginSwapped {
                    generation: 2,
                    plugin: Some(info),
                },
                SessionEvent::TelemetryInvalidated,
            ] if info.generation == 2 && info.descriptor.stable_id == loaded.descriptor.stable_id
        ),
        "configure_audio must emit PluginSwapped + TelemetryInvalidated, got: {reconfig_events:?}"
    );

    // Hot-swap emits PluginSwapped(gen=3, Some(_)) + TelemetryInvalidated.
    let swapped = session
        .hot_swap_plugin(clap_path, None)
        .expect("hot-swap plugin");
    assert_eq!(swapped.generation, 3);
    let swap_events = session.drain_events();
    assert!(
        matches!(
            swap_events.as_slice(),
            [
                SessionEvent::PluginSwapped {
                    generation: 3,
                    plugin: Some(_),
                },
                SessionEvent::TelemetryInvalidated,
            ]
        ),
        "unexpected hot-swap events: {swap_events:?}"
    );

    // Unload emits PluginSwapped(gen=4, None) + TelemetryInvalidated.
    session.unload_plugin().expect("unload plugin");
    assert_eq!(session.plugin_generation(), 4);
    let unload_events = session.drain_events();
    assert!(
        matches!(
            unload_events.as_slice(),
            [
                SessionEvent::PluginSwapped {
                    generation: 4,
                    plugin: None,
                },
                SessionEvent::TelemetryInvalidated,
            ]
        ),
        "unexpected unload events: {unload_events:?}"
    );
}

#[test]
fn param_gesture_midi_cc_step_audio_and_build_status_emit_session_events() {
    let modules = FsModules::new(examples_dir());
    let out_dir = tempfile::tempdir().expect("tempdir");
    let mut req = build_request(
        "stereo_lowpass.gedk",
        out_dir.path(),
        vec![BuildFormat::Clap],
    );
    req.enable_dev_telemetry = true;
    let built = build_plugin(&req, &modules).expect("build stereo_lowpass CLAP");
    let clap_path = built.artifact(BuildFormat::Clap).expect("clap artifact");

    let mut session = HostSession::new(DriverMode::Dummy, 48_000.0, 256).expect("host session");
    let loaded = session.load_plugin(clap_path, None).expect("load plugin");
    let _ = session.drain_events();
    let cutoff_param = &loaded.parameters[0].info;
    let param_id = cutoff_param.id;

    // Parameter gesture emits ParamSync for Begin, Change, End.
    session
        .apply_param_gesture(ParamGestureRequest {
            kind: ParamGestureKind::Begin,
            param_id: Some(param_id),
            index: None,
            slider: None,
            value: None,
            plain_value: None,
            origin: Some("panel".into()),
        })
        .expect("begin gesture");
    session
        .apply_param_gesture(ParamGestureRequest {
            kind: ParamGestureKind::Change,
            param_id: None,
            index: None,
            slider: Some(1),
            value: None,
            plain_value: Some(500.0),
            origin: Some("panel".into()),
        })
        .expect("change gesture");
    session
        .apply_param_gesture(ParamGestureRequest {
            kind: ParamGestureKind::End,
            param_id: Some(param_id),
            index: None,
            slider: None,
            value: None,
            plain_value: None,
            origin: Some("panel".into()),
        })
        .expect("end gesture");

    let gesture_events = session.drain_events();
    assert_eq!(
        gesture_events.len(),
        3,
        "expected 3 gesture ParamSync events"
    );
    match &gesture_events[1] {
        SessionEvent::ParamSync(sync) => {
            assert_eq!(sync.param_id, param_id);
            assert_eq!(sync.slider, Some(1));
            assert_eq!(sync.gesture, Some(ParamGestureKind::Change));
            assert_eq!(sync.origin, "panel");
            assert!(
                sync.text.starts_with("500"),
                "expected 500 Hz text, got {}",
                sync.text
            );
        }
        other => panic!("expected ParamSync, got {other:?}"),
    }

    // MIDI CC mapping + send_midi emits exactly one ParamSync with origin "midi-cc".
    session.set_midi_mapping(74, param_id).expect("map CC 74");
    assert!(session.drain_events().is_empty());
    let cc_syncs = session
        .send_midi(MidiSendRequest::Cc {
            channel: 0,
            cc: 74,
            value: 0.25,
        })
        .expect("send mapped CC");
    assert_eq!(cc_syncs.len(), 1);
    let cc_events = session.drain_events();
    assert_eq!(
        cc_events,
        vec![SessionEvent::ParamSync(cc_syncs[0].clone())],
        "mapped CC must emit exactly one ParamSync without duplicates"
    );
    assert_eq!(cc_syncs[0].origin, "midi-cc");

    // Hardware MIDI CC callback + poll_out_events emits exactly one ParamSync.
    let (mut midi_tx, _midi_rx) = rtrb::RingBuffer::<HostEvent>::new(8);
    let cc_cb = session.hardware_midi_cc_callback();
    gedk_fx_host::handle_hardware_midi_message(&[0xB0, 74, 64], &mut midi_tx, Some(&cc_cb));
    let polled = session.poll_out_events();
    assert_eq!(polled.len(), 1);
    let poll_events = session.drain_events();
    assert_eq!(
        poll_events,
        vec![SessionEvent::ParamSync(polled[0].clone())],
        "poll_out_events must emit exactly one ParamSync per hardware CC"
    );

    // step_audio emits TelemetryInvalidated (plus any pending hardware CC ParamSync).
    gedk_fx_host::handle_hardware_midi_message(&[0xB0, 74, 96], &mut midi_tx, Some(&cc_cb));
    let (_step, step_syncs) = session.step_audio(128, None).expect("step audio");
    assert_eq!(step_syncs.len(), 1);
    let step_events = session.drain_events();
    assert_eq!(
        step_events,
        vec![
            SessionEvent::ParamSync(step_syncs[0].clone()),
            SessionEvent::TelemetryInvalidated,
        ],
        "step_audio must emit ParamSync followed by TelemetryInvalidated"
    );

    // set_build_status emits BuildStatus.
    let status = BuildStatus {
        state: BuildState::Error,
        effect: Some("demo.gedk".into()),
        diagnostics: vec![BuildDiagnostic {
            file: Some("demo.gedk".into()),
            line: Some(3),
            column: Some(1),
            message: "syntax error".into(),
            severity: DiagnosticSeverity::Error,
        }],
    };
    session.set_build_status(status.clone());
    assert_eq!(
        session.drain_events(),
        vec![SessionEvent::BuildStatus(status)]
    );
}

#[test]
fn snapshot_recall_and_ab_toggle_emit_param_sync_events() {
    let modules = FsModules::new(examples_dir());
    let out_dir = tempfile::tempdir().expect("tempdir");
    let mut req = build_request(
        "stereo_lowpass.gedk",
        out_dir.path(),
        vec![BuildFormat::Clap],
    );
    req.enable_dev_telemetry = true;
    let built = build_plugin(&req, &modules).expect("build stereo_lowpass CLAP");
    let clap_path = built.artifact(BuildFormat::Clap).expect("clap artifact");

    let mut session = HostSession::new(DriverMode::Dummy, 48_000.0, 256).expect("host session");
    let loaded = session.load_plugin(clap_path, None).expect("load plugin");
    let _ = session.drain_events();
    let param_id = loaded.parameters[0].info.id;

    // Set 500 Hz -> save snapshot + store A.
    session
        .apply_param_gesture(ParamGestureRequest {
            kind: ParamGestureKind::Change,
            param_id: None,
            index: None,
            slider: Some(1),
            value: None,
            plain_value: Some(500.0),
            origin: Some("test".into()),
        })
        .expect("set 500 Hz");
    let _ = session.drain_events();

    let snap = session.save_snapshot("Warm".into()).expect("save snapshot");
    let (ab_a_store, _) = session.ab_action(AbAction::StoreA).expect("store A");
    assert_eq!(ab_a_store.active, AbSlot::A);
    assert!(ab_a_store.has_a);
    assert!(
        session.drain_events().is_empty(),
        "saving snapshot and storing A/B slot should not emit ParamSync"
    );

    // Set 8000 Hz -> store B.
    session
        .apply_param_gesture(ParamGestureRequest {
            kind: ParamGestureKind::Change,
            param_id: None,
            index: None,
            slider: Some(1),
            value: None,
            plain_value: Some(8000.0),
            origin: Some("test".into()),
        })
        .expect("set 8000 Hz");
    let _ = session.drain_events();
    let (ab_b_store, _) = session.ab_action(AbAction::StoreB).expect("store B");
    assert_eq!(ab_b_store.active, AbSlot::B);
    assert!(ab_b_store.has_b);
    assert!(session.drain_events().is_empty());

    // Recall snapshot -> emits ParamSync with origin "snapshot" and cutoff 500 Hz.
    let (_summary, snap_syncs) = session.recall_snapshot(&snap.id).expect("recall snapshot");
    let snap_events = session.drain_events();
    assert!(!snap_syncs.is_empty());
    assert_eq!(snap_events.len(), snap_syncs.len());
    let cutoff_sync = snap_events
        .iter()
        .find_map(|ev| match ev {
            SessionEvent::ParamSync(s) if s.param_id == param_id => Some(s),
            _ => None,
        })
        .expect("cutoff ParamSync on snapshot recall");
    assert_eq!(cutoff_sync.origin, "snapshot");
    assert!(
        cutoff_sync.text.starts_with("500"),
        "expected 500 Hz on snapshot recall, got {}",
        cutoff_sync.text
    );

    // Recall B -> emits ParamSync with origin "ab" and cutoff 8000 Hz.
    let (ab_status, _) = session.ab_action(AbAction::RecallB).expect("recall B");
    assert_eq!(ab_status.active, AbSlot::B);
    let b_events = session.drain_events();
    let b_cutoff = b_events
        .iter()
        .find_map(|ev| match ev {
            SessionEvent::ParamSync(s) if s.param_id == param_id => Some(s),
            _ => None,
        })
        .expect("cutoff ParamSync on RecallB");
    assert_eq!(b_cutoff.origin, "ab");
    assert!(
        b_cutoff.text.starts_with("8000"),
        "expected 8000 Hz on RecallB, got {}",
        b_cutoff.text
    );

    // Toggle B -> A emits ParamSync with origin "ab" and cutoff 500 Hz.
    let (toggled, _) = session.ab_action(AbAction::Toggle).expect("toggle to A");
    assert_eq!(toggled.active, AbSlot::A);
    let toggle_events = session.drain_events();
    let a_cutoff = toggle_events
        .iter()
        .find_map(|ev| match ev {
            SessionEvent::ParamSync(s) if s.param_id == param_id => Some(s),
            _ => None,
        })
        .expect("cutoff ParamSync on Toggle");
    assert_eq!(a_cutoff.origin, "ab");
    assert!(
        a_cutoff.text.starts_with("500"),
        "expected 500 Hz on Toggle to A, got {}",
        a_cutoff.text
    );

    // CopyAToB emits no events.
    let _ = session.ab_action(AbAction::CopyAToB).expect("copy A to B");
    assert!(session.drain_events().is_empty());
}
