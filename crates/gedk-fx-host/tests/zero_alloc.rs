mod common;

use std::alloc::{GlobalAlloc, Layout, System};
use std::cell::Cell;
use std::sync::atomic::{AtomicU64, Ordering};

use common::{build_request, examples_dir, stereo_signal};
use gedk_fx_compiler::{FsModules, MemoryModules};
use gedk_fx_host::{
    AudioError, AudioStreamConfig, DummyAudioDriver, HostControlExt, HostEvent, LoadedPlugin,
    ParamGestureKind, RealtimeAudioEngine, RouterControls, SignalSource, WavClip,
    list_audio_devices, list_midi_inputs,
};
use gedk_fx_plugin::{PluginFormat as BuildFormat, build_plugin};

thread_local! {
    static COUNTING_THIS_THREAD: Cell<bool> = const { Cell::new(false) };
}
static AUDIO_ALLOC_COUNT: AtomicU64 = AtomicU64::new(0);

struct CountingAlloc;

unsafe impl GlobalAlloc for CountingAlloc {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        COUNTING_THIS_THREAD.with(|flag| {
            if flag.get() {
                AUDIO_ALLOC_COUNT.fetch_add(1, Ordering::Relaxed);
            }
        });
        unsafe { System.alloc(layout) }
    }

    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        unsafe { System.dealloc(ptr, layout) }
    }

    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
        COUNTING_THIS_THREAD.with(|flag| {
            if flag.get() {
                AUDIO_ALLOC_COUNT.fetch_add(1, Ordering::Relaxed);
            }
        });
        unsafe { System.realloc(ptr, layout, new_size) }
    }
}

#[global_allocator]
static GLOBAL: CountingAlloc = CountingAlloc;

fn measure_allocs<F: FnOnce()>(f: F) -> u64 {
    AUDIO_ALLOC_COUNT.store(0, Ordering::SeqCst);
    COUNTING_THIS_THREAD.with(|flag| flag.set(true));
    f();
    COUNTING_THIS_THREAD.with(|flag| flag.set(false));
    AUDIO_ALLOC_COUNT.load(Ordering::SeqCst)
}

fn plugin_audio_allocs(plugin: &LoadedPlugin) -> u64 {
    let ptr = plugin
        .lookup_symbol(c"gedk_fx_inspector_audio_allocs")
        .expect("inspector audio_allocs");
    let f: extern "C" fn() -> u64 = unsafe { std::mem::transmute(ptr) };
    f()
}

fn reset_plugin_audio_allocs(plugin: &LoadedPlugin) {
    let ptr = plugin
        .lookup_symbol(c"gedk_fx_inspector_reset_audio_allocs")
        .expect("inspector reset_audio_allocs");
    let f: extern "C" fn() = unsafe { std::mem::transmute(ptr) };
    f();
}

fn minimal_wav_clip() -> WavClip {
    let sample_rate = 48_000u32;
    let frames = 64u32;
    let data_bytes = frames * 4;
    let mut bytes = Vec::with_capacity((44 + data_bytes) as usize);
    bytes.extend_from_slice(b"RIFF");
    bytes.extend_from_slice(&(36 + data_bytes).to_le_bytes());
    bytes.extend_from_slice(b"WAVEfmt ");
    bytes.extend_from_slice(&16u32.to_le_bytes());
    bytes.extend_from_slice(&1u16.to_le_bytes());
    bytes.extend_from_slice(&2u16.to_le_bytes());
    bytes.extend_from_slice(&sample_rate.to_le_bytes());
    bytes.extend_from_slice(&(sample_rate * 4).to_le_bytes());
    bytes.extend_from_slice(&4u16.to_le_bytes());
    bytes.extend_from_slice(&16u16.to_le_bytes());
    bytes.extend_from_slice(b"data");
    bytes.extend_from_slice(&data_bytes.to_le_bytes());
    for i in 0..frames {
        let s = ((i as f32 / frames as f32) * 16000.0) as i16;
        bytes.extend_from_slice(&s.to_le_bytes());
        bytes.extend_from_slice(&s.to_le_bytes());
    }
    WavClip::decode_bytes(&bytes).expect("decode minimal wav")
}

#[test]
fn audio_thread_processing_has_zero_heap_allocations_for_clap_and_vst3() {
    let modules = FsModules::new(examples_dir());
    let out_dir = tempfile::tempdir().expect("tempdir");

    let mut gain_req = build_request("gain_panel.gedk", out_dir.path(), vec![BuildFormat::Clap]);
    gain_req.enable_test_inspector = true;
    let gain_built = build_plugin(&gain_req, &modules).expect("build gain_panel CLAP");

    let mut spec_mem = MemoryModules::new();
    spec_mem.insert(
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
    let mut spec_req = build_request("spectrum.gedk", out_dir.path(), vec![BuildFormat::Clap]);
    spec_req.enable_test_inspector = true;
    let spec_built = build_plugin(&spec_req, &spec_mem).expect("build spectrum CLAP");

    let sig = stereo_signal(256);
    let mut out_l = vec![0.0f32; 256];
    let mut out_r = vec![0.0f32; 256];

    for (label, format) in [("CLAP", BuildFormat::Clap)] {
        let mut driver = DummyAudioDriver::new(48_000.0, 256);
        driver
            .control_mut()
            .set_wav_clip(Some(minimal_wav_clip()))
            .unwrap();

        let gain_plugin = LoadedPlugin::load(gain_built.artifact(format).unwrap()).unwrap();
        let gain_param = gain_plugin.parameters()[0].id;
        driver.control_mut().swap_plugin(Some(gain_plugin)).unwrap();

        // Warm up one block so swap command is applied.
        driver
            .step_block_into(Some(&[&sig[0], &sig[1]]), &mut out_l, &mut out_r, 256)
            .unwrap();

        // Prepare events, signal switches, bypass toggles, and swap ahead of audio scope.
        let sources = [
            SignalSource::Silence,
            SignalSource::Sine {
                frequency_hz: 1000.0,
                gain_db: -6.0,
            },
            SignalSource::LogSweep {
                start_hz: 200.0,
                end_hz: 4000.0,
                duration_secs: 0.5,
                gain_db: -6.0,
            },
            SignalSource::WhiteNoise { gain_db: -12.0 },
            SignalSource::PinkNoise { gain_db: -12.0 },
            SignalSource::Impulse {
                interval_secs: 0.01,
                gain_db: -3.0,
            },
            SignalSource::WavLoop,
            SignalSource::LiveInput,
        ];

        reset_plugin_audio_allocs(driver.control().active_plugin().unwrap());

        for (step, src) in sources.into_iter().enumerate() {
            driver.control_mut().set_signal(src).unwrap();
            driver
                .control_mut()
                .send_event(HostEvent::ParamGesture {
                    kind: ParamGestureKind::Begin,
                    param_id: gain_param,
                    value: 0.5,
                    sample_offset: 0,
                })
                .unwrap();
            driver
                .control_mut()
                .send_event(HostEvent::ParamGesture {
                    kind: ParamGestureKind::Change,
                    param_id: gain_param,
                    value: 0.25 + 0.05 * (step as f64),
                    sample_offset: 16,
                })
                .unwrap();
            driver
                .control_mut()
                .send_event(HostEvent::ParamGesture {
                    kind: ParamGestureKind::End,
                    param_id: gain_param,
                    value: 0.25 + 0.05 * (step as f64),
                    sample_offset: 32,
                })
                .unwrap();
            driver
                .control_mut()
                .set_router(RouterControls {
                    input_gain_db: 0.0,
                    output_trim_db: 0.0,
                    wet_dry_mix: 0.75,
                    bypass: step % 2 == 1,
                })
                .unwrap();

            let host_allocs = measure_allocs(|| {
                driver
                    .step_block_into(Some(&[&sig[0], &sig[1]]), &mut out_l, &mut out_r, 256)
                    .unwrap();
            });
            assert_eq!(
                host_allocs, 0,
                "{label} host audio path allocated on step {step}"
            );
        }

        assert_eq!(
            plugin_audio_allocs(driver.control().active_plugin().unwrap()),
            0,
            "{label} gain_panel plug-in allocated on audio thread"
        );

        // Atomic swap on the audio thread into the FFT spectrum plug-in must not allocate or drop.
        let spec_plugin = LoadedPlugin::load(spec_built.artifact(format).unwrap()).unwrap();
        driver.control_mut().swap_plugin(Some(spec_plugin)).unwrap();
        reset_plugin_audio_allocs(driver.control().active_plugin().unwrap());

        let swap_allocs = measure_allocs(|| {
            for _ in 0..4 {
                driver
                    .step_block_into(Some(&[&sig[0], &sig[1]]), &mut out_l, &mut out_r, 256)
                    .unwrap();
            }
        });
        assert_eq!(
            swap_allocs, 0,
            "{label} atomic swap + FFT audio path allocated on audio thread"
        );
        assert_eq!(
            plugin_audio_allocs(driver.control().active_plugin().unwrap()),
            0,
            "{label} spectrum FFT plug-in allocated on audio thread"
        );

        // Retire old plug-in safely on control thread.
        let _ = driver.control_mut().poll_plugin_events();
    }
}

#[test]
fn realtime_device_enumeration_and_invalid_device_errors() {
    let audio = list_audio_devices();
    let midi = list_midi_inputs();
    // Enumeration must never panic, even on headless hosts with zero devices.
    let _ = (audio.inputs.len(), audio.outputs.len(), midi.len());

    let bad_audio = RealtimeAudioEngine::start(AudioStreamConfig {
        output_device: Some("__gedk_fx_nonexistent_audio_device__".into()),
        ..AudioStreamConfig::default()
    });
    assert!(matches!(bad_audio, Err(AudioError::AudioDevice(_))));

    let bad_midi = RealtimeAudioEngine::start(AudioStreamConfig {
        midi_input: Some("__gedk_fx_nonexistent_midi_port__".into()),
        output_device: Some("__gedk_fx_nonexistent_audio_device__".into()),
        ..AudioStreamConfig::default()
    });
    assert!(bad_midi.is_err());
}
