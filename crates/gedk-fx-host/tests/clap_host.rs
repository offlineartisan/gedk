mod common;

use std::ffi::CStr;
use std::fs;

use common::{
    F32_TOL, LATENCY_TAIL_SRC, MIDI_SYNTH_SRC, as_f64_channels, assert_audio_close, build_request,
    examples_dir, stereo_signal,
};
use gedk_fx_compiler::{FsModules, MemoryModules, compile};
use gedk_fx_host::{HostError, HostEvent, LoadedPlugin, PluginFormat, PluginId, PluginOutEvent};
use gedk_fx_plugin::{PluginFormat as BuildFormat, build_plugin};
use gedk_ysfx_host::Effect as JsfxEffect;

#[test]
fn invalid_clap_paths_return_structured_errors() {
    let tmp = tempfile::tempdir().expect("tempdir");

    let missing = tmp.path().join("does_not_exist.clap");
    assert!(matches!(
        LoadedPlugin::load(&missing),
        Err(HostError::BundleNotFound(_))
    ));

    let unknown = tmp.path().join("not_a_plugin.txt");
    fs::write(&unknown, b"hello").unwrap();
    assert!(matches!(
        LoadedPlugin::load(&unknown),
        Err(HostError::UnsupportedFormat(_))
    ));

    let corrupt = tmp.path().join("corrupt.clap");
    fs::write(&corrupt, b"not a valid binary").unwrap();
    assert!(matches!(
        LoadedPlugin::load(&corrupt),
        Err(HostError::LibraryLoad { .. })
    ));

    let empty_bundle = tmp.path().join("empty.clap");
    fs::create_dir_all(empty_bundle.join("Contents/MacOS")).unwrap();
    assert!(matches!(
        LoadedPlugin::load(&empty_bundle),
        Err(HostError::BundleNotFound(_))
    ));
}

#[test]
fn clap_native_dsp_matches_ysfx_and_roundtrips_state() {
    let modules = FsModules::new(examples_dir());
    let out_dir = tempfile::tempdir().expect("tempdir");
    let built = build_plugin(
        &build_request(
            "stereo_lowpass.gedk",
            out_dir.path(),
            vec![BuildFormat::Clap],
        ),
        &modules,
    )
    .expect("build stereo_lowpass.clap");

    let bundle_path = built.artifact(BuildFormat::Clap).expect("clap artifact");
    let mut plugin = LoadedPlugin::load(bundle_path).expect("load stereo_lowpass.clap");

    let desc = plugin.descriptor();
    assert_eq!(desc.format, PluginFormat::Clap);
    assert_eq!(desc.id, PluginId::Clap("com.gedk.stereo-lowpass".into()));
    assert_eq!(desc.id.as_stable_id(), "com.gedk.stereo-lowpass");
    assert_eq!(desc.name, "Stereo lowpass");
    assert_eq!(plugin.audio_inputs().len(), 1);
    assert_eq!(plugin.audio_inputs()[0].channel_count, 2);
    assert_eq!(plugin.audio_outputs().len(), 1);
    assert_eq!(plugin.audio_outputs()[0].channel_count, 2);
    assert!(
        plugin
            .lookup_symbol(c"gedk_fx_inspector_instance_count")
            .is_none(),
        "production bundle must not export inspector symbols"
    );

    let params = plugin.parameters();
    assert_eq!(params.len(), 1);
    assert_eq!(params[0].name, "Cutoff (Hz)");
    assert!(params[0].is_automatable);
    let cutoff = params[0].id;

    let v1500 = plugin
        .text_to_value(cutoff, "1500 Hz")
        .expect("text_to_value");
    let text = plugin.value_to_text(cutoff, v1500).expect("value_to_text");
    assert!(text.contains("Hz") && text.starts_with("1500"), "{text}");

    plugin.activate(48_000.0, 256).expect("activate");

    let jsfx_compiled = compile("stereo_lowpass.gedk", &modules).expect("compile JSFX");
    let mut jsfx = JsfxEffect::load(&jsfx_compiled.jsfx).expect("load ysfx");
    let sig = stereo_signal(256);
    let sig_f64 = as_f64_channels(&sig);
    let in_slices: [&[f32]; 2] = [&sig[0], &sig[1]];
    let mut out_l = vec![0.0f32; 256];
    let mut out_r = vec![0.0f32; 256];
    let mut out_events = [PluginOutEvent::GestureBegin(0); 16];

    for &(hz, label) in &[
        (2000.0, "clap default 2000Hz"),
        (500.0, "clap sweep 500Hz"),
        (8000.0, "clap sweep 8000Hz"),
    ] {
        jsfx.set_slider(1, hz);
        let expected = jsfx.process(&sig_f64, 2);
        let value = plugin
            .text_to_value(cutoff, &format!("{hz}"))
            .expect("cutoff value");
        let events = [HostEvent::ParamValue {
            param_id: cutoff,
            value,
            sample_offset: 0,
        }];
        {
            let mut out_slices: [&mut [f32]; 2] = [&mut out_l, &mut out_r];
            plugin
                .process_block(&in_slices, &mut out_slices, 256, &events, &mut out_events)
                .expect("process_block");
        }
        assert_audio_close(&expected, &[out_l.clone(), out_r.clone()], F32_TOL, label);
    }

    // State save and restore.
    let v1234 = plugin.text_to_value(cutoff, "1234.5").unwrap();
    let v9000 = plugin.text_to_value(cutoff, "9000").unwrap();
    {
        let mut out_slices: [&mut [f32]; 2] = [&mut out_l, &mut out_r];
        plugin
            .process_block(
                &in_slices,
                &mut out_slices,
                16,
                &[HostEvent::ParamValue {
                    param_id: cutoff,
                    value: v1234,
                    sample_offset: 0,
                }],
                &mut out_events,
            )
            .unwrap();
    }
    let saved = plugin.save_state().expect("save_state");
    assert!(!saved.is_empty());
    {
        let mut out_slices: [&mut [f32]; 2] = [&mut out_l, &mut out_r];
        plugin
            .process_block(
                &in_slices,
                &mut out_slices,
                16,
                &[HostEvent::ParamValue {
                    param_id: cutoff,
                    value: v9000,
                    sample_offset: 0,
                }],
                &mut out_events,
            )
            .unwrap();
    }
    assert!((plugin.get_param(cutoff).unwrap() - v9000).abs() < 1e-6);
    plugin.load_state(&saved).expect("load_state");
    assert!((plugin.get_param(cutoff).unwrap() - v1234).abs() < 1e-6);
    plugin.poll_main_thread();
}

#[test]
fn clap_serialize_latency_tail_midi_and_symbol_lookup() {
    let modules = FsModules::new(examples_dir());
    let out_dir = tempfile::tempdir().expect("tempdir");

    // 1. Native Rust DSP (`peak_hold.gedk`) + dev symbol lookup + save/load state round-trip.
    let mut peak_req = build_request("peak_hold.gedk", out_dir.path(), vec![BuildFormat::Clap]);
    peak_req.enable_test_inspector = true;
    let peak_built = build_plugin(&peak_req, &modules).expect("build peak_hold.clap");

    let peak_bundle = peak_built.artifact(BuildFormat::Clap).unwrap();
    let mut peak = LoadedPlugin::load(peak_bundle).expect("load peak_hold.clap");
    assert!(
        peak.lookup_symbol(CStr::from_bytes_with_nul(b"gedk_fx_inspector_instance_count\0").unwrap())
            .is_some(),
        "dev-inspector bundle must expose inspector symbols via lookup_symbol"
    );

    peak.activate(48_000.0, 256).expect("activate peak_hold");
    let jsfx_compiled = compile("peak_hold.gedk", &modules).expect("compile peak_hold JSFX");
    let mut jsfx = JsfxEffect::load(&jsfx_compiled.jsfx).expect("load ysfx");
    let sig = stereo_signal(256);
    let expected = jsfx.process(&as_f64_channels(&sig), 2);
    let mut out_l = vec![0.0f32; 256];
    let mut out_r = vec![0.0f32; 256];
    let mut out_events = [PluginOutEvent::GestureBegin(0); 8];
    {
        let mut out_slices: [&mut [f32]; 2] = [&mut out_l, &mut out_r];
        peak.process_block(
            &[&sig[0], &sig[1]],
            &mut out_slices,
            256,
            &[],
            &mut out_events,
        )
        .unwrap();
    }
    assert_audio_close(
        &expected,
        &[out_l.clone(), out_r.clone()],
        F32_TOL,
        "clap peak_hold",
    );

    let saved = peak.save_state().expect("save peak_hold state");
    let mut fresh = LoadedPlugin::load(peak_bundle).expect("load fresh peak_hold");
    fresh.activate(48_000.0, 256).unwrap();
    fresh.load_state(&saved).unwrap();
    assert_eq!(
        fresh.save_state().unwrap(),
        saved,
        "state must survive save/restore"
    );

    // 2. Latency and tail (`pdc_delay = 128`, `ext_tail_size = 2400`).
    let mut mem = MemoryModules::new();
    mem.insert("lat_tail.gedk", LATENCY_TAIL_SRC);
    let lat_built = build_plugin(
        &build_request("lat_tail.gedk", out_dir.path(), vec![BuildFormat::Clap]),
        &mem,
    )
    .expect("build lat_tail.clap");
    let mut lat = LoadedPlugin::load(lat_built.artifact(BuildFormat::Clap).unwrap()).unwrap();
    lat.activate(48_000.0, 64).unwrap();
    assert_eq!(lat.latency_samples(), 128);
    {
        let mut zl = vec![0.0f32; 16];
        let mut zr = vec![0.0f32; 16];
        let mut out_slices: [&mut [f32]; 2] = [&mut zl, &mut zr];
        lat.process_block(
            &[&sig[0][..16], &sig[1][..16]],
            &mut out_slices,
            16,
            &[],
            &mut out_events,
        )
        .unwrap();
    }
    assert_eq!(lat.tail_samples(), 2400);

    // 3. MIDI Note On / Note Off / CC 74.
    let mut synth_mem = MemoryModules::new();
    synth_mem.insert("midi_host_synth.gedk", MIDI_SYNTH_SRC);
    let synth_built = build_plugin(
        &build_request(
            "midi_host_synth.gedk",
            out_dir.path(),
            vec![BuildFormat::Clap],
        ),
        &synth_mem,
    )
    .expect("build midi_host_synth.clap");
    let mut synth = LoadedPlugin::load(synth_built.artifact(BuildFormat::Clap).unwrap()).unwrap();
    assert_eq!(synth.audio_inputs().len(), 0);
    assert_eq!(synth.audio_outputs().len(), 1);
    assert_eq!(synth.note_inputs().len(), 1);
    synth.activate(48_000.0, 128).unwrap();

    let mut sl = vec![0.0f32; 128];
    let mut sr = vec![0.0f32; 128];
    {
        let mut out_slices: [&mut [f32]; 2] = [&mut sl, &mut sr];
        synth
            .process_block(
                &[],
                &mut out_slices,
                128,
                &[
                    HostEvent::NoteOn {
                        channel: 0,
                        key: 69,
                        velocity: 0.8,
                        sample_offset: 0,
                    },
                    HostEvent::MidiCc {
                        channel: 0,
                        cc: 74,
                        value: 1.0,
                        sample_offset: 0,
                    },
                ],
                &mut out_events,
            )
            .unwrap();
    }
    let max_loud = sl.iter().map(|v| v.abs()).fold(0.0f32, f32::max);
    assert!(max_loud > 0.7, "expected loud note output, got {max_loud}");

    {
        let mut out_slices: [&mut [f32]; 2] = [&mut sl, &mut sr];
        synth
            .process_block(
                &[],
                &mut out_slices,
                128,
                &[HostEvent::MidiCc {
                    channel: 0,
                    cc: 74,
                    value: 0.0,
                    sample_offset: 0,
                }],
                &mut out_events,
            )
            .unwrap();
    }
    let max_soft = sl.iter().map(|v| v.abs()).fold(0.0f32, f32::max);
    assert!(
        max_soft > 0.1 && max_soft < max_loud * 0.35,
        "expected CC 74=0 to attenuate output: soft={max_soft} loud={max_loud}"
    );

    {
        let mut out_slices: [&mut [f32]; 2] = [&mut sl, &mut sr];
        synth
            .process_block(
                &[],
                &mut out_slices,
                64,
                &[HostEvent::NoteOff {
                    channel: 0,
                    key: 69,
                    velocity: 0.0,
                    sample_offset: 0,
                }],
                &mut out_events,
            )
            .unwrap();
    }
    assert!(sl[..64].iter().all(|&v| v == 0.0));
}
