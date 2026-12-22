//! Integration tests for the opt-in dev telemetry C ABI on CLAP bundles.

mod common;

use std::ffi::c_void;
use std::path::Path;

use common::clap::LoadedClapPlugin;
use common::{examples_dir, shared_cache_dir};
use libloading::Library;
use gedk_fx_compiler::{FsModules, MemoryModules};
use gedk_fx_plugin::{PluginBuildRequest, PluginFormat, build_plugin};

const DEV_TELEMETRY_SYMBOLS: &[&[u8]] = &[
    b"gedk_fx_dev_telemetry_abi_version\0",
    b"gedk_fx_dev_telemetry_latest_instance_id\0",
    b"gedk_fx_dev_telemetry_descriptor_json\0",
    b"gedk_fx_dev_telemetry_plain_to_normalized\0",
    b"gedk_fx_dev_telemetry_normalized_to_plain\0",
    b"gedk_fx_dev_telemetry_probe_count\0",
    b"gedk_fx_dev_telemetry_probe_value\0",
    b"gedk_fx_dev_telemetry_display_count\0",
    b"gedk_fx_dev_telemetry_display_len\0",
    b"gedk_fx_dev_telemetry_display_read\0",
    b"gedk_fx_dev_telemetry_render_rgba\0",
];

fn request(
    entry: &str,
    out: &Path,
    formats: Vec<PluginFormat>,
    dev_telemetry: bool,
) -> PluginBuildRequest {
    let mut req = PluginBuildRequest::new(entry, out);
    req.formats = formats;
    req.release = false;
    req.cache_dir = Some(shared_cache_dir());
    req.enable_dev_telemetry = dev_telemetry;
    req
}

fn has_symbol(lib: &Library, sym: &[u8]) -> bool {
    unsafe { lib.get::<*const c_void>(sym) }.is_ok()
}

fn read_descriptor_json(lib: &Library, id: u64) -> serde_json::Value {
    let f: unsafe extern "C" fn(u64, *mut u8, u32) -> u32 = unsafe {
        *lib.get(b"gedk_fx_dev_telemetry_descriptor_json\0")
            .expect("descriptor_json symbol")
    };
    let len = unsafe { f(id, std::ptr::null_mut(), 0) } as usize;
    assert!(len > 0, "descriptor JSON must be non-empty");
    let mut buf = vec![0u8; len];
    let written = unsafe { f(id, buf.as_mut_ptr(), len as u32) } as usize;
    assert_eq!(written, len);
    serde_json::from_slice(&buf).expect("valid descriptor JSON")
}

#[test]
fn production_clap_bundle_omits_dev_telemetry_and_inspector_symbols() {
    let modules = FsModules::new(examples_dir());
    let out_dir = tempfile::tempdir().expect("tempdir");
    let built = build_plugin(
        &request(
            "stereo_lowpass.gedk",
            out_dir.path(),
            vec![PluginFormat::Clap],
            false,
        ),
        &modules,
    )
    .expect("build production CLAP");

    let clap_lib = unsafe { Library::new(built.clap_binary_path()) }.expect("load clap");

    for (label, lib) in [("clap", &clap_lib)] {
        assert!(
            !has_symbol(lib, b"gedk_fx_inspector_instance_count\0"),
            "production {label} binary exported inspector symbol"
        );
        for sym in DEV_TELEMETRY_SYMBOLS {
            assert!(
                !has_symbol(lib, sym),
                "production {label} binary exported dev telemetry symbol {:?}",
                String::from_utf8_lossy(sym)
            );
        }
    }
}

#[test]
fn dev_telemetry_exports_slider_map_and_named_probes() {
    let modules = FsModules::new(examples_dir());
    let out_dir = tempfile::tempdir().expect("tempdir");
    let built = build_plugin(
        &request(
            "gain_panel.gedk",
            out_dir.path(),
            vec![PluginFormat::Clap],
            true,
        ),
        &modules,
    )
    .expect("build dev-telemetry gain_panel");

    let mut clap = LoadedClapPlugin::load(&built.clap_binary_path());
    let abi_ver: extern "C" fn() -> u32 =
        unsafe { *clap.lib.get(b"gedk_fx_dev_telemetry_abi_version\0").unwrap() };
    assert_eq!(abi_ver(), 1);

    let latest_id: extern "C" fn() -> u64 = unsafe {
        *clap
            .lib
            .get(b"gedk_fx_dev_telemetry_latest_instance_id\0")
            .unwrap()
    };
    let id = latest_id();
    assert!(id > 0);

    let desc = read_descriptor_json(&clap.lib, id);
    let sliders = desc["sliders"].as_array().expect("sliders array");
    assert_eq!(sliders.len(), 3);
    assert_eq!(sliders[0]["slider"], 1);
    assert_eq!(sliders[0]["index"], 0);
    assert_eq!(sliders[0]["param_id_str"], "s1");
    assert_eq!(sliders[0]["min"], -24.0);
    assert_eq!(sliders[0]["max"], 12.0);
    assert_eq!(sliders[1]["slider"], 2);
    assert_eq!(sliders[1]["index"], 1);
    assert_eq!(sliders[2]["slider"], 3);
    assert_eq!(sliders[2]["index"], 2);

    let meters = desc["meters"].as_array().expect("meters array");
    let meter_names: Vec<&str> = meters
        .iter()
        .map(|m| m["name"].as_str().expect("meter name"))
        .collect();
    assert!(meter_names.contains(&"Peak L"), "meters: {meter_names:?}");
    assert!(meter_names.contains(&"Peak R"), "meters: {meter_names:?}");
    assert!(meter_names.contains(&"Peak hold"), "meters: {meter_names:?}");

    assert_eq!(desc["ui"]["width"], 340);
    assert_eq!(desc["ui"]["height"], 200);

    // Normalized <-> plain conversion matches slider range (-24..=12 dB).
    let p2n: unsafe extern "C" fn(u64, u32, f64, *mut f64) -> bool = unsafe {
        *clap
            .lib
            .get(b"gedk_fx_dev_telemetry_plain_to_normalized\0")
            .unwrap()
    };
    let n2p: unsafe extern "C" fn(u64, u32, f64, *mut f64) -> bool = unsafe {
        *clap
            .lib
            .get(b"gedk_fx_dev_telemetry_normalized_to_plain\0")
            .unwrap()
    };
    let mut norm = 0.0;
    assert!(unsafe { p2n(id, 0, -6.0, &mut norm) });
    assert!((norm - 0.5).abs() < 1e-5, "norm={norm}");
    let mut plain = 0.0;
    assert!(unsafe { n2p(id, 0, norm, &mut plain) });
    assert!((plain - (-6.0)).abs() < 1e-4, "plain={plain}");

    // Process audio and read lock-free named meter probes.
    clap.activate(48_000.0, 128);
    let block = vec![vec![0.75f64; 128], vec![0.5f64; 128]];
    let _ = clap.process(&block, 2, 128, &[]);

    let probe_val: unsafe extern "C" fn(u64, u32, *mut f64) -> bool =
        unsafe { *clap.lib.get(b"gedk_fx_dev_telemetry_probe_value\0").unwrap() };
    let peak_l_idx = meters.iter().find(|m| m["name"] == "Peak L").unwrap()["index"]
        .as_u64()
        .unwrap() as u32;
    let mut peak_l = 0.0;
    assert!(unsafe { probe_val(id, peak_l_idx, &mut peak_l) });
    assert!(
        (peak_l - 0.75).abs() < 1e-3,
        "expected peakL ~0.75, got {peak_l}"
    );
}

#[test]
fn dev_telemetry_reads_named_triple_buffered_display_buffer() {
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
    let built = build_plugin(
        &request(
            "spectrum.gedk",
            out_dir.path(),
            vec![PluginFormat::Clap],
            true,
        ),
        &modules,
    )
    .expect("build dev-telemetry spectrum");

    let mut clap = LoadedClapPlugin::load(&built.clap_binary_path());
    let latest_id: extern "C" fn() -> u64 = unsafe {
        *clap
            .lib
            .get(b"gedk_fx_dev_telemetry_latest_instance_id\0")
            .unwrap()
    };
    let id = latest_id();
    let desc = read_descriptor_json(&clap.lib, id);
    let displays = desc["displays"].as_array().expect("displays array");
    assert_eq!(displays.len(), 1);
    assert_eq!(displays[0]["name"], "bins");
    assert_eq!(displays[0]["length"], 256);

    clap.activate(48_000.0, 256);
    let tone: Vec<f64> = (0..1024)
        .map(|n| 0.9 * (2.0 * std::f64::consts::PI * 3000.0 * n as f64 / 48_000.0).sin())
        .collect();
    for chunk in tone.chunks(256) {
        let input = vec![chunk.to_vec(), chunk.to_vec()];
        let _ = clap.process(&input, 2, 256, &[]);
    }

    let read_display: unsafe extern "C" fn(u64, u32, *mut f64, u32) -> u32 =
        unsafe { *clap.lib.get(b"gedk_fx_dev_telemetry_display_read\0").unwrap() };
    let mut bins = vec![0.0f64; 256];
    let n = unsafe { read_display(id, 0, bins.as_mut_ptr(), 256) } as usize;
    assert_eq!(n, 256);
    let (peak_bin, peak) =
        bins.iter().enumerate().skip(1).fold(
            (0, 0.0),
            |acc, (k, &v)| if v > acc.1 { (k, v) } else { acc },
        );
    assert_eq!(peak_bin, 32, "expected 3 kHz sine at bin 32");
    assert!(peak > 0.5, "expected peak > 0.5, got {peak}");
}
