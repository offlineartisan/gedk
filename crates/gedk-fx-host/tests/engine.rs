mod common;

use std::f32::consts::PI;

use common::{
    F32_TOL, as_f64_channels, assert_audio_close, build_request, examples_dir, stereo_signal,
};
use gedk_fx_compiler::{FsModules, compile};
use gedk_fx_host::{
    DummyAudioDriver, HostControlExt, HostEvent, LoadedPlugin, RouterControls, SignalSource,
    WavClip,
};
use gedk_fx_plugin::{PluginFormat as BuildFormat, build_plugin};
use gedk_ysfx_host::Effect as JsfxEffect;

fn encode_pcm16_wav(sample_rate: u32, left: &[f32], right: &[f32]) -> Vec<u8> {
    let frames = left.len();
    let channels = 2u16;
    let bits_per_sample = 16u16;
    let byte_rate = sample_rate * u32::from(channels) * u32::from(bits_per_sample / 8);
    let block_align = channels * (bits_per_sample / 8);
    let data_bytes = (frames * usize::from(block_align)) as u32;
    let riff_size = 36 + data_bytes;

    let mut out = Vec::with_capacity((44 + data_bytes) as usize);
    out.extend_from_slice(b"RIFF");
    out.extend_from_slice(&riff_size.to_le_bytes());
    out.extend_from_slice(b"WAVE");
    out.extend_from_slice(b"fmt ");
    out.extend_from_slice(&16u32.to_le_bytes());
    out.extend_from_slice(&1u16.to_le_bytes()); // PCM
    out.extend_from_slice(&channels.to_le_bytes());
    out.extend_from_slice(&sample_rate.to_le_bytes());
    out.extend_from_slice(&byte_rate.to_le_bytes());
    out.extend_from_slice(&block_align.to_le_bytes());
    out.extend_from_slice(&bits_per_sample.to_le_bytes());
    out.extend_from_slice(b"data");
    out.extend_from_slice(&data_bytes.to_le_bytes());
    for i in 0..frames {
        let l = (left[i].clamp(-1.0, 1.0) * 32767.0).round() as i16;
        let r = (right[i].clamp(-1.0, 1.0) * 32767.0).round() as i16;
        out.extend_from_slice(&l.to_le_bytes());
        out.extend_from_slice(&r.to_le_bytes());
    }
    out
}

#[test]
fn signal_router_generates_all_sources_and_metrics() {
    let sr = 48_000.0;
    let mut driver = DummyAudioDriver::new(sr, 512);

    // 1. Silence.
    driver
        .control_mut()
        .set_signal(SignalSource::Silence)
        .unwrap();
    let out = driver.step_block(None, 256).unwrap();
    assert!(out.channels[0].iter().all(|&v| v == 0.0));
    assert_eq!(out.metrics.output_peak, [0.0, 0.0]);
    assert_eq!(out.metrics.frames_processed, 256);

    // 2. Tunable sine (1000 Hz at -6.0206 dB ~= 0.5 amplitude).
    driver
        .control_mut()
        .set_signal(SignalSource::Sine {
            frequency_hz: 1000.0,
            gain_db: -6.0206,
        })
        .unwrap();
    let out = driver.step_block(None, 480).unwrap();
    let peak = out.metrics.output_peak[0];
    assert!((peak - 0.5).abs() < 0.01, "expected ~0.5 peak, got {peak}");
    // 1000 Hz at 48 kHz = 48 samples/cycle -> 10 upward zero crossings in 480 samples.
    let crossings = out.channels[0]
        .windows(2)
        .filter(|w| w[0] <= 0.0 && w[1] > 0.0)
        .count();
    assert!((9..=10).contains(&crossings), "crossings={crossings}");

    // 3. Log sweep.
    driver
        .control_mut()
        .set_signal(SignalSource::LogSweep {
            start_hz: 200.0,
            end_hz: 4000.0,
            duration_secs: 0.25,
            gain_db: -6.0,
        })
        .unwrap();
    let sweep = driver.step_block(None, 512).unwrap();
    assert!(sweep.metrics.output_peak[0] > 0.45 && sweep.metrics.output_peak[0] < 0.55);

    // 4. White noise & Pink noise.
    driver
        .control_mut()
        .set_signal(SignalSource::WhiteNoise { gain_db: -6.0 })
        .unwrap();
    let white = driver.step_block(None, 512).unwrap();
    assert!(white.metrics.output_rms[0] > 0.1 && white.metrics.output_peak[0] <= 0.52);

    driver
        .control_mut()
        .set_signal(SignalSource::PinkNoise { gain_db: -6.0 })
        .unwrap();
    let pink = driver.step_block(None, 512).unwrap();
    assert!(pink.metrics.output_rms[0] > 0.02 && pink.metrics.output_rms[0].is_finite());

    // 5. Periodic impulse (every 100 samples at 48 kHz = 100/48000 s).
    driver
        .control_mut()
        .set_signal(SignalSource::Impulse {
            interval_secs: 100.0 / sr,
            gain_db: 0.0,
        })
        .unwrap();
    let imp = driver.step_block(None, 300).unwrap();
    let hits: Vec<usize> = imp.channels[0]
        .iter()
        .enumerate()
        .filter_map(|(i, &v)| (v > 0.9).then_some(i))
        .collect();
    assert_eq!(hits, vec![0, 100, 200]);

    // 6. Pre-decoded looping WAV.
    let wav_l = [0.1f32, 0.2, 0.3, 0.4];
    let wav_r = [-0.1f32, -0.2, -0.3, -0.4];
    let clip = WavClip::decode_bytes(&encode_pcm16_wav(48_000, &wav_l, &wav_r)).unwrap();
    driver.control_mut().set_wav_clip(Some(clip)).unwrap();
    driver
        .control_mut()
        .set_signal(SignalSource::WavLoop)
        .unwrap();
    let loop_out = driver.step_block(None, 8).unwrap();
    for i in 0..8 {
        assert!((loop_out.channels[0][i] - wav_l[i % 4]).abs() < 1e-4);
        assert!((loop_out.channels[1][i] - wav_r[i % 4]).abs() < 1e-4);
    }

    // 7. Live input + gain + trim.
    driver
        .control_mut()
        .set_signal(SignalSource::LiveInput)
        .unwrap();
    driver
        .control_mut()
        .set_router(RouterControls {
            input_gain_db: 6.0206,   // ~2x
            output_trim_db: -6.0206, // ~0.5x
            wet_dry_mix: 1.0,
            bypass: false,
        })
        .unwrap();
    let live_l = vec![0.25f32; 64];
    let live_r = vec![-0.25f32; 64];
    let live_out = driver.step_block(Some(&[&live_l, &live_r]), 64).unwrap();
    assert!((live_out.channels[0][0] - 0.25).abs() < 1e-3);
    assert!((live_out.channels[1][0] + 0.25).abs() < 1e-3);
}

#[test]
fn dummy_driver_glitch_free_bypass_wet_dry_and_atomic_swap_with_state() {
    let modules = FsModules::new(examples_dir());
    let out_dir = tempfile::tempdir().expect("tempdir");
    let built = build_plugin(
        &build_request("stereo_lowpass.gedk", out_dir.path(), vec![BuildFormat::Clap]),
        &modules,
    )
    .expect("build stereo_lowpass CLAP");

    let clap_path = built.artifact(BuildFormat::Clap).unwrap();
    let mut driver = DummyAudioDriver::new(48_000.0, 256);
    driver
        .control_mut()
        .set_signal(SignalSource::LiveInput)
        .unwrap();

    let plugin = LoadedPlugin::load(clap_path).unwrap();
    let cutoff = plugin.parameters()[0].id;
    let v500 = plugin.text_to_value(cutoff, "500").unwrap();
    driver.control_mut().swap_plugin(Some(plugin)).unwrap();
    driver
        .control_mut()
        .send_event(HostEvent::ParamValue {
            param_id: cutoff,
            value: v500,
            sample_offset: 0,
        })
        .unwrap();

    // Verify unity-router pass through DummyAudioDriver matches gedk-ysfx-host sample-for-sample.
    let jsfx_compiled = compile("stereo_lowpass.gedk", &modules).unwrap();
    let mut jsfx = JsfxEffect::load(&jsfx_compiled.jsfx).unwrap();
    jsfx.set_slider(1, 500.0);
    let sig = stereo_signal(256);
    let expected = jsfx.process(&as_f64_channels(&sig), 2);
    let rendered = driver.step_block(Some(&[&sig[0], &sig[1]]), 256).unwrap();
    assert_audio_close(
        &expected,
        &[rendered.channels[0].clone(), rendered.channels[1].clone()],
        F32_TOL,
        "dummy driver CLAP match",
    );

    // Wet/dry mix = 0.0 returns pure dry input.
    driver
        .control_mut()
        .set_router(RouterControls {
            wet_dry_mix: 0.0,
            ..RouterControls::default()
        })
        .unwrap();
    let dry_out = driver.step_block(Some(&[&sig[0], &sig[1]]), 256).unwrap();
    for i in 0..256 {
        assert!((dry_out.channels[0][i] - sig[0][i]).abs() < 1e-6);
    }

    // Glitch-free bypass crossfade: feed a steady 10 kHz tone heavily attenuated by 500 Hz LPF,
    // toggle bypass on, and confirm smooth transition without a hard step jump.
    driver
        .control_mut()
        .set_router(RouterControls {
            wet_dry_mix: 1.0,
            bypass: false,
            ..RouterControls::default()
        })
        .unwrap();
    let dc = vec![0.8f32; 256];
    let hi: Vec<f32> = (0..256)
        .map(|i| 0.8 * (2.0 * PI * 10_000.0 * i as f32 / 48_000.0).sin())
        .collect();
    let _ = driver.step_block(Some(&[&hi, &dc]), 256).unwrap();

    driver
        .control_mut()
        .set_router(RouterControls {
            wet_dry_mix: 1.0,
            bypass: true,
            ..RouterControls::default()
        })
        .unwrap();
    let fade = driver.step_block(Some(&[&hi, &dc]), 256).unwrap();
    // First sample starts near wet (heavily filtered hi), last sample settles to dry hi.
    assert!(fade.channels[0][0].abs() < 0.25);
    let settled = driver.step_block(Some(&[&hi, &dc]), 256).unwrap();
    for i in 0..256 {
        assert!(
            (settled.channels[0][i] - hi[i]).abs() < 1e-5,
            "settled bypass sample {i} mismatch"
        );
    }

    // Atomic hot-swap preserving state across CLAP instance reload.
    driver
        .control_mut()
        .set_router(RouterControls::default())
        .unwrap();
    let replacement = LoadedPlugin::load(clap_path).unwrap();
    driver
        .control_mut()
        .swap_plugin_preserving_state(replacement)
        .unwrap();
    let _ = driver.step_block(Some(&[&sig[0], &sig[1]]), 16).unwrap();
    let _ = driver.control_mut().poll_plugin_events();
    let active = driver.control().active_plugin().expect("active plugin");
    assert!(
        (active.get_param(cutoff).unwrap() - v500).abs() < 1e-6,
        "parameter value must survive atomic swap"
    );
}

#[test]
fn hardware_midi_cc_callback_updates_mapped_param_and_emits_sync() {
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
    .expect("build stereo_lowpass CLAP");

    let clap_path = built.artifact(BuildFormat::Clap).unwrap();
    let mut session =
        gedk_fx_host::session::HostSession::new(gedk_fx_host::DriverMode::Dummy, 48_000.0, 256).unwrap();
    let info = session.load_plugin(clap_path, None).unwrap();
    let param = &info.parameters[0];
    let param_id = param.info.id;
    let min_v = param.info.min_value;
    let max_v = param.info.max_value;

    session.set_midi_mapping(74, param_id).unwrap();

    let (mut midi_tx, mut midi_rx) = rtrb::RingBuffer::<HostEvent>::new(16);
    let cc_cb = session.hardware_midi_cc_callback();

    // Hardware MIDI CC #74 = 64 on channel 2 (0xB2) + Note On (must not trigger CC mapping).
    gedk_fx_host::handle_hardware_midi_message(&[0xB2, 74, 64], &mut midi_tx, Some(&cc_cb));
    gedk_fx_host::handle_hardware_midi_message(&[0x90, 60, 100], &mut midi_tx, Some(&cc_cb));

    assert!(matches!(
        midi_rx.pop(),
        Ok(HostEvent::MidiRaw {
            data: [0xB2, 74, 64],
            ..
        })
    ));
    assert!(matches!(
        midi_rx.pop(),
        Ok(HostEvent::MidiRaw {
            data: [0x90, 60, 100],
            ..
        })
    ));

    let syncs = session.poll_out_events();
    assert_eq!(syncs.len(), 1, "expected exactly one CC param.sync event");
    assert_eq!(syncs[0].origin, "midi-cc");
    assert_eq!(syncs[0].param_id, param_id);
    let expected = min_v + (max_v - min_v) * (64.0 / 127.0);
    assert!(
        (syncs[0].value - expected).abs() < 1e-6,
        "expected mapped value {expected}, got {}",
        syncs[0].value
    );
    let updated = session.plugin_info().unwrap().parameters[0].value;
    assert!(
        (updated - expected).abs() < 1e-5,
        "expected plugin parameter {expected}, got {updated}"
    );
}
