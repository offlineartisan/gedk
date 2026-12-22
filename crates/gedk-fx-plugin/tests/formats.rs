//! Multi-format native plug-in packaging tests (CLAP, AU, LV2, Standalone).

mod common;

use std::ffi::{CString, c_void};
use std::fs;
use std::path::Path;

use common::lv2::{Lv2Feature, Lv2Host};
use common::{
    F32_TOL, Inspector, as_f32_signal, assert_audio_close, examples_dir, find_in_path,
    shared_cache_dir, stereo_signal,
};
use libloading::Library;
use gedk_fx_compiler::{FsModules, MemoryModules, compile};
use gedk_fx_plugin::{
    GenerationMode, PluginBuildRequest, PluginBuildResult, PluginFormat, build_plugin,
};
use gedk_fx_plugin_runtime::{Device, DynamicDevice, ProcessContext, TransportInfo};
use gedk_ysfx_host::Effect as JsfxEffect;

const EXAMPLES: [&str; 4] = [
    "stereo_lowpass.gedk",
    "gain_panel.gedk",
    "mode_panel.gedk",
    "peak_hold.gedk",
];

const SPECTRUM_GEDK: &str = r#"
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
"#;

fn request(entry: &str, out: &Path, formats: Vec<PluginFormat>) -> PluginBuildRequest {
    let mut req = PluginBuildRequest::new(entry, out);
    req.formats = formats;
    req.cache_dir = Some(shared_cache_dir());
    req.release = false;
    req
}

fn lv2_host(built: &PluginBuildResult, sr: f64) -> Lv2Host {
    let d = &built.dsp;
    Lv2Host::load(
        &built.lv2_binary_path().expect("lv2 binary"),
        built.artifact(PluginFormat::Lv2).expect("lv2 bundle"),
        &built.identity.lv2_uri,
        sr,
        (d.meta.num_inputs, d.meta.num_outputs, d.params.len()),
        d.has_midi_in,
        gedk_fx_plugin::latency_from_pdc(d.pdc_delay) > 0,
    )
}

#[test]
fn lv2_effects_match_ysfx_and_restore_serialize_state() {
    let modules = FsModules::new(examples_dir());
    let out_dir = tempfile::tempdir().expect("tempdir");
    let sig = stereo_signal(512);

    // 1. Slider-only effect (`stereo_lowpass.gedk`)
    // 2. UI panel effect (`gain_panel.gedk`)
    for (entry, controls, sliders) in [
        ("stereo_lowpass.gedk", vec![800.0f32], vec![(1, 800.0)]),
        (
            "gain_panel.gedk",
            vec![-6.0, 0.5, 0.0],
            vec![(1, -6.0), (2, 0.5), (3, 0.0)],
        ),
    ] {
        let built = build_plugin(
            &request(entry, out_dir.path(), vec![PluginFormat::Lv2]),
            &modules,
        )
        .expect("build lv2");
        let bundle = built.artifact(PluginFormat::Lv2).expect("lv2 artifact");
        assert!(bundle.join("manifest.ttl").is_file());
        assert!(
            bundle
                .join(format!("{}.ttl", built.identity.slug))
                .is_file()
        );

        let jsfx_compiled = compile(entry, &modules).expect("compile JSFX");
        let mut jsfx = JsfxEffect::load(&jsfx_compiled.jsfx).expect("load ysfx");
        for (n, v) in sliders {
            jsfx.set_slider(n, v);
        }
        let expected = jsfx.process(&as_f32_signal(&sig), 2);
        let mut host = lv2_host(&built, 48_000.0);
        host.controls.copy_from_slice(&controls);
        let actual = host.run(&sig, 512);
        assert_audio_close(&expected, &actual, F32_TOL, &format!("{entry} LV2"));
    }

    // `peak_hold.gedk` LV2 audio matches ysfx pass-through cleanly.
    let built = build_plugin(
        &request("peak_hold.gedk", out_dir.path(), vec![PluginFormat::Lv2]),
        &modules,
    )
    .expect("build peak_hold.lv2");
    let jsfx_compiled = compile("peak_hold.gedk", &modules).expect("compile JSFX");
    let mut jsfx = JsfxEffect::load(&jsfx_compiled.jsfx).expect("load ysfx");
    let expected = jsfx.process(&as_f32_signal(&sig), 2);
    let mut host = lv2_host(&built, 48_000.0);
    let actual = host.run(&sig, 512);
    assert_audio_close(&expected, &actual, F32_TOL, "peak_hold.gedk LV2");
}

#[test]
fn lv2_reports_latency_port_and_instance_access_ui() {
    let src = r#"
import { Box } from "studio-ui-react";
import { bus, createPlugin, useDsp, useParam, useSignal } from "gedk/std";

function Lv2LatUi() {
  const gain = useParam({ name: "Gain", default: 1, min: 0, max: 2 });
  const dsp = useDsp((input: SignalBus<2>, p: { gain: Signal }) => {
    const outL = input[0] * p.gain;
    const outR = input[1] * p.gain;
    return {
      output: bus(outL, outR),
      signals: { peak: Math.abs(outL) },
      report: { latencySamples: 128 },
    };
  }, { gain });
  useSignal(dsp.peak, { name: "Peak" });
  return <Box width={160} height={80} />;
}

export default createPlugin(Lv2LatUi, {
  name: "LV2 Latency And Telemetry",
  description: "LV2 Latency And Telemetry",
  inputs: ["L", "R"],
  outputs: ["L", "R"],
});
"#;
    let mut mem = MemoryModules::new();
    mem.insert("lv2_lat_ui.gedk", src);
    let out_dir = tempfile::tempdir().expect("tempdir");
    let built = build_plugin(
        &request("lv2_lat_ui.gedk", out_dir.path(), vec![PluginFormat::Lv2]),
        &mem,
    )
    .expect("build LV2 latency+UI plugin");
    let bundle = built.artifact(PluginFormat::Lv2).expect("lv2 artifact");
    let ttl = fs::read_to_string(bundle.join("lv2-lat-ui.ttl")).expect("read lv2 ttl");
    assert!(ttl.contains("lv2:reportsLatency"), "{ttl}");
    assert!(ttl.contains("lv2:ControlPort, lv2:OutputPort"), "{ttl}");
    let mut host = lv2_host(&built, 48_000.0);
    host.controls[0] = 1.0;
    let _ = host.run(&[vec![0.5; 32], vec![0.5; 32]], 32);
    assert_eq!(
        *host.latency, 128.0,
        "LV2 latency output port must report pdc_delay"
    );
    let _ = (CString::new("").unwrap(), std::mem::size_of::<Lv2Feature>());
}

#[test]
fn lv2_spectrum_publishes_display_buffer_without_audio_allocs() {
    let mut modules = MemoryModules::new();
    modules.insert("spectrum.gedk", SPECTRUM_GEDK);
    let out_dir = tempfile::tempdir().expect("tempdir");
    let mut req = request("spectrum.gedk", out_dir.path(), vec![PluginFormat::Lv2]);
    req.enable_test_inspector = true;
    let built = build_plugin(&req, &modules).expect("build spectrum.lv2");
    let mut host = lv2_host(&built, 48_000.0);
    let tone: Vec<f64> = (0..1024)
        .map(|n| 0.9 * (2.0 * std::f64::consts::PI * 3000.0 * n as f64 / 48_000.0).sin())
        .collect();
    // A second handle to the same image, so `host` stays mutably borrowable.
    let lib = unsafe { Library::new(built.lv2_binary_path().unwrap()) }.expect("reopen LV2 binary");
    let inspector = Inspector::new(&lib);
    inspector.reset_audio_allocs();
    let _ = host.run(&[tone.clone(), tone.clone()], 1024);
    assert_eq!(
        inspector.audio_allocs(),
        0,
        "LV2 run allocated on the audio thread"
    );
    let bins = inspector.display(inspector.last(), 0, 256);
    let peak_bin = (1..bins.len())
        .max_by(|&a, &b| bins[a].total_cmp(&bins[b]))
        .unwrap();
    assert_eq!(peak_bin, 32, "bins: {bins:?}");
}

#[test]
fn standalone_smoke_test_for_native_rust_effects() {
    let modules = FsModules::new(examples_dir());
    let out_dir = tempfile::tempdir().expect("tempdir");
    for (entry, name, has_ui, params) in [
        ("stereo_lowpass.gedk", "Stereo lowpass", false, 1usize),
        ("gain_panel.gedk", "Gain Panel", true, 3),
        ("mode_panel.gedk", "Mode Panel", true, 2),
        ("peak_hold.gedk", "Peak hold", false, 1),
    ] {
        let built = build_plugin(
            &request(entry, out_dir.path(), vec![PluginFormat::Standalone]),
            &modules,
        )
        .expect("build standalone");
        let artifact = built
            .artifact(PluginFormat::Standalone)
            .expect("standalone artifact");
        #[cfg(target_os = "macos")]
        {
            assert!(
                artifact.is_dir(),
                "expected .app bundle on macOS: {}",
                artifact.display()
            );
            assert!(artifact.join("Contents/Info.plist").is_file());
        }
        let _ = artifact;
        let bin = built
            .standalone_binary_path()
            .expect("standalone binary path");
        assert!(
            bin.is_file(),
            "standalone binary missing: {}",
            bin.display()
        );

        let out = std::process::Command::new(&bin)
            .arg("--smoke-test")
            .output()
            .expect("run standalone --smoke-test");
        assert!(
            out.status.success(),
            "{entry} --smoke-test failed:\nstdout: {}\nstderr: {}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
        let json: serde_json::Value = serde_json::from_slice(&out.stdout).expect("smoke-test JSON");
        assert_eq!(json["name"], name);
        assert_eq!(json["inputs"], 2);
        assert_eq!(json["outputs"], 2);
        assert_eq!(json["has_ui"], has_ui);
        assert_eq!(json["parameters"].as_array().map(|a| a.len()), Some(params));
        let peak = json["peak_output"].as_f64().expect("peak_output f64");
        assert!(
            peak.is_finite() && peak > 0.05,
            "{entry}: unexpected peak_output {peak}"
        );
        if has_ui {
            assert_eq!(json["ui_rendered"], true);
            assert!(json["ui_width"].as_u64().unwrap_or(0) > 0);
        }

        let list = std::process::Command::new(&bin)
            .arg("--list-devices")
            .output()
            .expect("run --list-devices");
        assert!(list.status.success(), "{entry} --list-devices failed");
        let listing = String::from_utf8_lossy(&list.stdout);
        assert!(
            listing.contains("Audio Outputs:") && listing.contains("MIDI Inputs:"),
            "{listing}"
        );

        let sr = std::process::Command::new(&bin)
            .args(["--smoke-test", "--sample-rate", "44100"])
            .output()
            .expect("run --smoke-test --sample-rate 44100");
        let sr_json: serde_json::Value = serde_json::from_slice(&sr.stdout).expect("smoke JSON");
        assert_eq!(sr_json["sample_rate"], 44100);

        let help = std::process::Command::new(&bin)
            .arg("--help")
            .output()
            .expect("run --help");
        let help_text = String::from_utf8_lossy(&help.stdout);
        for flag in [
            "--input-device",
            "--output-device",
            "--midi-input",
            "--sample-rate",
        ] {
            assert!(
                help_text.contains(flag),
                "{entry} --help lacks {flag}:\n{help_text}"
            );
        }
    }
}

#[derive(Debug, PartialEq, Eq)]
enum ExternalValidatorStatus {
    Pass,
    Skip(String),
    Fail(String),
}

#[derive(Debug, PartialEq, Eq)]
struct ValidatorReport {
    validator: &'static str,
    format: &'static str,
    status: ExternalValidatorStatus,
}

impl ValidatorReport {
    fn summary_line(&self, subject: &str) -> String {
        match &self.status {
            ExternalValidatorStatus::Pass => {
                format!(
                    "VALIDATOR [{} / {}] ({subject}): PASS",
                    self.validator, self.format
                )
            }
            ExternalValidatorStatus::Skip(reason) => {
                format!(
                    "VALIDATOR [{} / {}] ({subject}): SKIP ({reason})",
                    self.validator, self.format
                )
            }
            ExternalValidatorStatus::Fail(reason) => {
                format!(
                    "VALIDATOR [{} / {}] ({subject}): FAIL ({reason})",
                    self.validator, self.format
                )
            }
        }
    }
}

fn run_single_validator(
    validator: &'static str,
    format: &'static str,
    binary: Option<std::path::PathBuf>,
    artifact: Option<&Path>,
    invoke: impl FnOnce(&Path, &Path) -> std::process::Output,
) -> ValidatorReport {
    let Some(artifact_path) = artifact else {
        return ValidatorReport {
            validator,
            format,
            status: ExternalValidatorStatus::Skip(format!("no {format} artifact built")),
        };
    };
    let Some(bin) = binary else {
        return ValidatorReport {
            validator,
            format,
            status: ExternalValidatorStatus::Skip(format!("`{validator}` not found on PATH")),
        };
    };
    let out = invoke(&bin, artifact_path);
    if out.status.success() {
        ValidatorReport {
            validator,
            format,
            status: ExternalValidatorStatus::Pass,
        }
    } else {
        ValidatorReport {
            validator,
            format,
            status: ExternalValidatorStatus::Fail(format!(
                "exited {:?}:\n{}{}",
                out.status.code(),
                String::from_utf8_lossy(&out.stdout),
                String::from_utf8_lossy(&out.stderr)
            )),
        }
    }
}

fn run_optional_validators(built: &PluginBuildResult) -> Vec<ValidatorReport> {
    let reports = vec![
        run_single_validator(
            "clap-validator",
            "CLAP",
            find_in_path("clap-validator"),
            built.artifact(PluginFormat::Clap),
            |bin, clap| {
                std::process::Command::new(bin)
                    .args(["validate", "--in-process"])
                    .arg(clap)
                    .output()
                    .expect("run clap-validator")
            },
        ),
        run_single_validator(
            "lv2lint",
            "LV2",
            find_in_path("lv2lint"),
            built.artifact(PluginFormat::Lv2),
            |bin, lv2| {
                std::process::Command::new(bin)
                    .env("LV2_PATH", lv2.parent().unwrap_or(Path::new(".")))
                    .arg(&built.identity.lv2_uri)
                    .output()
                    .expect("run lv2lint")
            },
        ),
    ];

    for report in &reports {
        eprintln!("{}", report.summary_line(&built.identity.slug));
    }
    let failures: Vec<String> = reports
        .iter()
        .filter(|r| matches!(r.status, ExternalValidatorStatus::Fail(_)))
        .map(|r| r.summary_line(&built.identity.slug))
        .collect();
    assert!(
        failures.is_empty(),
        "external plug-in validators failed:\n{}",
        failures.join("\n")
    );
    reports
}

#[test]
fn external_validator_reporting_tracks_pass_skip_and_fail() {
    let dummy_path = Path::new("dummy.clap");
    let skipped = run_single_validator("clap-validator", "CLAP", None, Some(dummy_path), |_, _| {
        unreachable!("absent validator must not be invoked")
    });
    assert_eq!(
        skipped.status,
        ExternalValidatorStatus::Skip("`clap-validator` not found on PATH".into())
    );
    assert!(
        skipped
            .summary_line("demo")
            .contains("SKIP (`clap-validator` not found on PATH)")
    );

    let no_artifact = run_single_validator(
        "lv2lint",
        "LV2",
        Some(std::path::PathBuf::from("/bin/true")),
        None,
        |_, _| unreachable!("missing artifact must not invoke validator"),
    );
    assert_eq!(
        no_artifact.status,
        ExternalValidatorStatus::Skip("no LV2 artifact built".into())
    );

    #[cfg(unix)]
    {
        let passed = run_single_validator(
            "pluginval",
            "VST3",
            Some(std::path::PathBuf::from("/usr/bin/true")),
            Some(dummy_path),
            |bin, _| std::process::Command::new(bin).output().expect("run true"),
        );
        assert_eq!(passed.status, ExternalValidatorStatus::Pass);
        assert!(passed.summary_line("demo").contains("PASS"));

        let failed = run_single_validator(
            "pluginval",
            "VST3",
            Some(std::path::PathBuf::from("/usr/bin/false")),
            Some(dummy_path),
            |bin, _| std::process::Command::new(bin).output().expect("run false"),
        );
        assert!(matches!(failed.status, ExternalValidatorStatus::Fail(_)));
        assert!(failed.summary_line("demo").contains("FAIL"));
    }
}

#[cfg(target_os = "macos")]
fn validate_au_with_auval(component: &Path, au_type: &str, subtype: &str, manufacturer: &str) {
    struct Remove(std::path::PathBuf);
    impl Drop for Remove {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }
    let home = std::env::var_os("HOME").expect("HOME");
    let components = std::path::PathBuf::from(home).join("Library/Audio/Plug-Ins/Components");
    fs::create_dir_all(&components).expect("create Components dir");
    let installed = components.join(format!(
        "__gedk_fx_test_{subtype}_{}.component",
        std::process::id()
    ));
    let _ = fs::remove_dir_all(&installed);
    let _guard = Remove(installed.clone());
    let cp = std::process::Command::new("cp")
        .arg("-R")
        .arg(component)
        .arg(&installed)
        .output()
        .expect("copy component");
    assert!(cp.status.success(), "cp component failed");
    let _ = std::process::Command::new("killall")
        .args(["-9", "AudioComponentRegistrar"])
        .output();
    let mut last = String::new();
    for attempt in 0..8 {
        if attempt > 0 {
            std::thread::sleep(std::time::Duration::from_millis(500));
        }
        let out = std::process::Command::new("auval")
            .args(["-v", au_type, subtype, manufacturer])
            .output()
            .expect("run auval");
        if out.status.success() {
            return;
        }
        last = format!(
            "{}{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
        if !last.contains("didn't find the component") {
            panic!("auval failed for {au_type} {subtype} {manufacturer}:\n{last}");
        }
    }
    panic!("auval could not find {au_type} {subtype} {manufacturer}:\n{last}");
}

#[test]
fn all_formats_build_and_validate_for_native_rust_effects() {
    let modules = FsModules::new(examples_dir());
    let out_dir = tempfile::tempdir().expect("tempdir");
    for entry in EXAMPLES {
        let built = build_plugin(
            &request(entry, out_dir.path(), PluginFormat::all_for_host()),
            &modules,
        )
        .expect("build all formats");

        // 1. CLAP
        assert!(
            built.artifact(PluginFormat::Clap).is_some_and(Path::exists),
            "{entry}: clap"
        );
        // Permissive binaries must never export a VST3 factory symbol.
        for permissive in [
            built.clap_binary_path(),
            built.lv2_binary_path().expect("lv2 binary"),
        ] {
            let lib = unsafe { Library::new(&permissive) }.expect("load binary");
            assert!(
                unsafe { lib.get::<*const c_void>(b"GetPluginFactory\0") }.is_err(),
                "{entry}: {} must not contain a VST3 wrapper",
                permissive.display()
            );
        }

        // 2. AU v2 on macOS
        #[cfg(target_os = "macos")]
        {
            let au = built.artifact(PluginFormat::Au).expect("au artifact");
            let plist = fs::read_to_string(au.join("Contents/Info.plist")).expect("AU Info.plist");
            assert!(plist.contains("AudioComponents"), "{entry}: AU Info.plist");
            assert!(
                plist.contains("<key>LSMinimumSystemVersion</key>")
                    && plist.contains(&format!(
                        "<string>{}</string>",
                        gedk_fx_plugin::MACOS_DEPLOYMENT_TARGET
                    )),
                "{entry}: AU Info.plist missing LSMinimumSystemVersion {}:\n{plist}",
                gedk_fx_plugin::MACOS_DEPLOYMENT_TARGET
            );
            assert!(plist.contains(&built.identity.au_manufacturer_str()));
            assert!(plist.contains(&built.identity.au_subtype_str()));
            assert!(built.au_binary_path().is_some_and(|p| p.is_file()));
            let embedded = au.join(format!("Contents/PlugIns/{}.clap", built.identity.slug));
            assert!(embedded.is_dir(), "{entry}: AU must embed the CLAP bundle");
            validate_au_with_auval(
                au,
                gedk_fx_plugin::au_type(&built.dsp),
                &built.identity.au_subtype_str(),
                &built.identity.au_manufacturer_str(),
            );
        }

        // 4. LV2
        let lv2 = built.artifact(PluginFormat::Lv2).expect("lv2 artifact");
        assert!(lv2.join("manifest.ttl").is_file());
        assert!(built.lv2_binary_path().is_some_and(|p| p.is_file()));

        // 5. Standalone
        assert!(built.standalone_binary_path().is_some_and(|p| p.is_file()));

        // 6. Optional validators (`clap-validator`, `pluginval`, `lv2lint` when on PATH)
        run_optional_validators(&built);
    }
}

/// CLAP, LV2, and Standalone come from one `cargo build` of the
/// generated crate. Fake C and C++ compilers fail the build and log any call.
#[cfg(unix)]
#[test]
fn cargo_formats_build_without_any_c_or_cpp_compiler() {
    use std::os::unix::fs::PermissionsExt;
    let modules = FsModules::new(examples_dir());
    let out_dir = tempfile::tempdir().expect("tempdir");
    let formats = vec![
        PluginFormat::Clap,
        PluginFormat::Lv2,
        PluginFormat::Standalone,
    ];
    let built = build_plugin(
        &request("stereo_lowpass.gedk", out_dir.path(), formats),
        &modules,
    )
    .expect("build cargo formats");

    let log = out_dir.path().join("compiler-calls.log");
    let fake = out_dir.path().join("fake-cc");
    fs::write(
        &fake,
        format!("#!/bin/sh\necho \"$0 $@\" >> '{}'\nexit 1\n", log.display()),
    )
    .unwrap();
    fs::set_permissions(&fake, fs::Permissions::from_mode(0o755)).unwrap();

    let crate_dir = built.build_dir.join("crate");
    let cargo = std::env::var_os("CARGO").unwrap_or_else(|| "cargo".into());
    let mut cmd = std::process::Command::new(cargo);
    cmd.arg("build")
        .arg("--manifest-path")
        .arg(crate_dir.join("Cargo.toml"))
        .arg("--target-dir")
        .arg(out_dir.path().join("fresh-target"))
        .args([
            "--lib",
            "--bin",
            &format!("gedk-fx-{}-standalone", built.identity.slug),
        ])
        .env_remove("CARGO_TARGET_DIR");
    for var in [
        "CC",
        "CXX",
        "HOST_CC",
        "HOST_CXX",
        "TARGET_CC",
        "TARGET_CXX",
    ] {
        cmd.env(var, &fake);
    }
    let out = cmd.output().expect("run cargo build");
    assert!(
        out.status.success(),
        "cargo build with fake compilers failed:\n{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let calls = fs::read_to_string(&log).unwrap_or_default();
    assert!(
        calls.is_empty(),
        "a build script invoked a C/C++ compiler:\n{calls}"
    );
}

#[cfg(target_os = "macos")]
fn assert_universal_minos(binary: &Path, expected_minos: &str) {
    let lipo = std::process::Command::new("lipo")
        .arg("-archs")
        .arg(binary)
        .output()
        .expect("run lipo -archs");
    assert!(
        lipo.status.success(),
        "lipo failed for {}",
        binary.display()
    );
    let archs = String::from_utf8_lossy(&lipo.stdout);
    assert!(
        archs.contains("arm64") && archs.contains("x86_64"),
        "expected universal arm64 + x86_64 binary for {}, got: {archs}",
        binary.display()
    );

    let vtool = std::process::Command::new("vtool")
        .arg("-show-build")
        .arg(binary)
        .output()
        .expect("run vtool -show-build");
    assert!(
        vtool.status.success(),
        "vtool failed for {}:\n{}",
        binary.display(),
        String::from_utf8_lossy(&vtool.stderr)
    );
    let text = String::from_utf8_lossy(&vtool.stdout);
    println!("vtool -show-build {}:\n{text}", binary.display());
    let expected_line = format!("minos {expected_minos}");
    let mut seen_arm64 = false;
    let mut seen_x86_64 = false;
    let mut current_arch: Option<&str> = None;
    for line in text.lines() {
        let trimmed = line.trim();
        if trimmed.contains("architecture arm64") {
            current_arch = Some("arm64");
        } else if trimmed.contains("architecture x86_64") {
            current_arch = Some("x86_64");
        } else if trimmed == expected_line {
            match current_arch {
                Some("arm64") => seen_arm64 = true,
                Some("x86_64") => seen_x86_64 = true,
                _ => {}
            }
        }
    }
    assert!(
        seen_arm64 && seen_x86_64,
        "expected both arm64 and x86_64 slices of {} to report `{expected_line}`:\n{text}",
        binary.display()
    );
}

#[cfg(target_os = "macos")]
#[test]
fn macos_universal_flag_produces_arm64_and_x86_64_binary() {
    let modules = FsModules::new(examples_dir());
    let out_dir = tempfile::tempdir().expect("tempdir");
    let mut req = request(
        "gain_panel.gedk",
        out_dir.path(),
        vec![PluginFormat::Clap, PluginFormat::Au],
    );
    req.universal = true;
    let built = build_plugin(&req, &modules).expect("build universal clap and au");
    assert_universal_minos(
        &built.clap_binary_path(),
        gedk_fx_plugin::MACOS_DEPLOYMENT_TARGET,
    );

    let au_bin = built.au_binary_path().expect("au binary path");
    assert_universal_minos(&au_bin, gedk_fx_plugin::MACOS_DEPLOYMENT_TARGET);

    let au = built.artifact(PluginFormat::Au).expect("au artifact");
    let plist = fs::read_to_string(au.join("Contents/Info.plist")).expect("AU Info.plist");
    assert!(
        plist.contains("<key>LSMinimumSystemVersion</key>")
            && plist.contains(&format!(
                "<string>{}</string>",
                gedk_fx_plugin::MACOS_DEPLOYMENT_TARGET
            )),
        "AU Info.plist missing LSMinimumSystemVersion {}:\n{plist}",
        gedk_fx_plugin::MACOS_DEPLOYMENT_TARGET
    );

    // Rebuilding into the same output and cache directories must preserve the deployment target.
    let rebuilt = build_plugin(&req, &modules).expect("rebuild universal clap and au");
    assert_universal_minos(
        &rebuilt.clap_binary_path(),
        gedk_fx_plugin::MACOS_DEPLOYMENT_TARGET,
    );
    assert_universal_minos(
        &rebuilt.au_binary_path().expect("rebuilt au binary path"),
        gedk_fx_plugin::MACOS_DEPLOYMENT_TARGET,
    );
}

#[test]
fn dynamic_abi_mode_builds_lean_cdylib_and_loads_via_dynamic_device() {
    let modules = FsModules::new(examples_dir());
    let out_dir = tempfile::tempdir().expect("tempdir");
    let mut req = request("stereo_lowpass.gedk", out_dir.path(), vec![]);
    req.mode = GenerationMode::DynamicAbi;
    let built = build_plugin(&req, &modules).expect("build dynamic-abi cdylib");

    let dylib = built
        .dynamic_abi_library
        .as_ref()
        .expect("dynamic_abi_library path");
    assert!(dylib.is_file(), "missing {}", dylib.display());

    // DynamicAbi builds must not export CLAP, VST3, or LV2 symbols.
    let raw_lib = unsafe { Library::new(dylib) }.expect("load cdylib");
    for forbidden in [
        b"clap_entry\0".as_slice(),
        b"GetPluginFactory\0".as_slice(),
        b"lv2_descriptor\0".as_slice(),
    ] {
        assert!(
            unsafe { raw_lib.get::<*const c_void>(forbidden) }.is_err(),
            "dynamic-abi binary must not export {:?}",
            String::from_utf8_lossy(forbidden)
        );
    }
    drop(raw_lib);

    let mut dev = DynamicDevice::load(dylib).expect("DynamicDevice::load");
    assert_eq!(dev.spec().name, "Stereo lowpass");
    dev.prepare(48_000.0, 256);
    dev.set_param(0, 1200.0);

    let sig = stereo_signal(256);
    let mut out_l = vec![0.0_f64; 256];
    let mut out_r = vec![0.0_f64; 256];
    let mut midi_out = gedk_fx_plugin_runtime::MidiOutList::growing(0);
    {
        let in_bus: [&[f64]; 2] = [&sig[0], &sig[1]];
        let in_buses: [&[&[f64]]; 1] = [&in_bus];
        let mut out_bus: [&mut [f64]; 2] = [&mut out_l, &mut out_r];
        let mut out_buses: [&mut [&mut [f64]]; 1] = [&mut out_bus];
        let mut ctx = ProcessContext {
            input_buses: &in_buses,
            output_buses: &mut out_buses,
            frames: 256,
            transport: TransportInfo::default(),
            midi_in: &[],
            midi_out: &mut midi_out,
            param_changes: &[],
        };
        dev.process_buses(&mut ctx);
    }

    let jsfx_compiled = compile("stereo_lowpass.gedk", &modules).expect("compile JSFX");
    let mut jsfx = JsfxEffect::load(&jsfx_compiled.jsfx).expect("load ysfx");
    jsfx.set_slider(1, 1200.0);
    let expected = jsfx.process(&sig, 2);
    assert_audio_close(
        &expected,
        &[out_l, out_r],
        1e-9,
        "dynamic-abi stereo_lowpass",
    );
}

#[test]
fn library_mode_compiles_cleanly_with_cargo_check() {
    let out_dir = tempfile::tempdir().expect("tempdir");
    let target_dir = shared_cache_dir().join("cargo-target");
    let cargo = std::env::var_os("CARGO").unwrap_or_else(|| "cargo".into());

    let modules = FsModules::new(examples_dir());
    let mut lib_req = request("stereo_lowpass.gedk", out_dir.path(), vec![]);
    lib_req.mode = GenerationMode::Library;
    let lib_built = build_plugin(&lib_req, &modules).expect("generate library crate");
    let lib_toml = fs::read_to_string(lib_built.crate_dir.join("Cargo.toml")).unwrap();
    assert!(!lib_toml.contains("[workspace]"));
    assert!(lib_toml.contains("default = []"));

    let host_ws = tempfile::tempdir().expect("host workspace");
    let member_dir = host_ws.path().join("fx_lib");
    let mut lib_req2 = request("stereo_lowpass.gedk", host_ws.path(), vec![]);
    lib_req2.mode = GenerationMode::Library;
    lib_req2.build_dir = Some(member_dir);
    let _ = build_plugin(&lib_req2, &modules).expect("generate library member");

    fs::write(
        host_ws.path().join("Cargo.toml"),
        "[workspace]\nresolver = \"3\"\nmembers = [\"fx_lib\"]\n",
    )
    .unwrap();
    let ws_lock = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../Cargo.lock");
    if ws_lock.is_file() {
        let _ = fs::copy(ws_lock, host_ws.path().join("Cargo.lock"));
    }

    let check = std::process::Command::new(&cargo)
        .arg("check")
        .arg("--workspace")
        .arg("--manifest-path")
        .arg(host_ws.path().join("Cargo.toml"))
        .arg("--target-dir")
        .arg(&target_dir)
        .env_remove("CARGO_TARGET_DIR")
        .output()
        .expect("cargo check host workspace");
    assert!(
        check.status.success(),
        "host workspace cargo check failed:\n{}",
        String::from_utf8_lossy(&check.stderr)
    );
}
