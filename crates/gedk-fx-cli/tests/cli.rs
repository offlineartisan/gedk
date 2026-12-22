use std::process::Command;

const GAIN: &str = r#"import { createPlugin, useDsp, useParam, bus } from "gedk/std";

function Root() {
  const gain = useParam({ id: "gain", name: "Gain", min: 0, max: 2, default: 1 });
  useDsp((input, p) => bus(input[0] * p.gain, input[1] * p.gain), { gain });
  return null;
}

export default createPlugin(Root, { name: "Gain", description: "Gain", inputs: ["L", "R"], outputs: ["L", "R"] });
"#;

fn gedk() -> Command {
    Command::new(env!("CARGO_BIN_EXE_gedk-fx"))
}

#[test]
fn version_prints_name() {
    let out = gedk().arg("--version").output().unwrap();
    assert!(out.status.success());
    assert!(String::from_utf8_lossy(&out.stdout).starts_with("gedk-fx "));
}

#[test]
fn check_and_build_both_targets() {
    let dir = tempfile::tempdir().unwrap();
    let src = dir.path().join("src");
    std::fs::create_dir_all(src.join("effects")).unwrap();
    let entry = src.join("effects/Gain.gedk");
    std::fs::write(&entry, GAIN).unwrap();

    let check = gedk()
        .arg("check")
        .arg(&entry)
        .arg("--root")
        .arg(&src)
        .output()
        .unwrap();
    assert!(
        check.status.success(),
        "{}",
        String::from_utf8_lossy(&check.stderr)
    );

    let out = dir.path().join("out");
    for (target, ext, marker) in [
        ("jsfx", "jsfx", "desc:Gain"),
        ("rust", "rs", "pub struct Dsp"),
    ] {
        let build = gedk()
            .args(["build"])
            .arg(&entry)
            .args(["--root"])
            .arg(&src)
            .args(["--out"])
            .arg(&out)
            .args(["--target", target])
            .output()
            .unwrap();
        assert!(
            build.status.success(),
            "{}",
            String::from_utf8_lossy(&build.stderr)
        );
        let text = std::fs::read_to_string(out.join(format!("effects/Gain.{ext}"))).unwrap();
        assert!(text.contains(marker), "{target} output lacks `{marker}`");
    }
}

#[test]
fn errors_exit_nonzero() {
    let dir = tempfile::tempdir().unwrap();
    let entry = dir.path().join("Bad.gedk");
    std::fs::write(
        &entry,
        "import { nope } from \"gedk/std\";\nexport default nope(;\n",
    )
    .unwrap();
    let check = gedk().arg("check").arg(&entry).output().unwrap();
    assert!(!check.status.success());
    assert!(String::from_utf8_lossy(&check.stderr).contains("error"));

    let usage = gedk().arg("check").output().unwrap();
    assert_eq!(usage.status.code(), Some(2));
}

#[test]
fn init_writes_declarations() {
    let dir = tempfile::tempdir().unwrap();
    let out = gedk().arg("init").arg(dir.path()).output().unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let text = std::fs::read_to_string(dir.path().join("gedk.d.ts")).unwrap();
    assert!(text.contains("declare module \"gedk/std\""));
}

#[test]
fn plugin_init_writes_device_declarations() {
    let dir = tempfile::tempdir().unwrap();
    let out = gedk()
        .args(["plugin", "init"])
        .arg(dir.path())
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let written = std::fs::read_to_string(dir.path().join("gedk.d.ts")).unwrap();
    assert_eq!(written, gedk_fx_compiler::DECLARATIONS);
}

#[test]
fn host_rejects_a_missing_bundle() {
    let out = gedk()
        .args(["host", "measure", "no-such-plugin.clap"])
        .output()
        .unwrap();
    assert!(!out.status.success());
    assert!(String::from_utf8_lossy(&out.stderr).contains("cannot load"));
}

#[test]
fn host_measures_and_processes_a_dev_telemetry_build() {
    let dir = tempfile::tempdir().unwrap();
    let example = concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../examples/gain_panel.gedk"
    );
    let cache = concat!(env!("CARGO_TARGET_TMPDIR"), "/host-plugin-cache");
    let built = gedk()
        .args([
            "plugin",
            "build",
            example,
            "--format",
            "clap",
            "--dev-telemetry",
        ])
        .args(["--cache-dir", cache, "--out"])
        .arg(dir.path())
        .output()
        .unwrap();
    assert!(
        built.status.success(),
        "{}",
        String::from_utf8_lossy(&built.stderr)
    );
    let bundle = dir.path().join("gain-panel.clap");

    let out = gedk()
        .args(["host", "measure"])
        .arg(&bundle)
        .args([
            "--json",
            "--passes",
            "1",
            "--seconds",
            "0.1",
            "--instances",
            "2",
        ])
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let report: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(report["latency_samples"], 0);
    assert!(report["cpu_time_per_block_us"].as_f64().unwrap() > 0.0);
    assert!(report["memory_per_instance_bytes"].is_number());

    let out = gedk()
        .args(["host", "describe"])
        .arg(&bundle)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let described: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(described["reportedLatency"], 0);
    assert!(described["parameters"].is_array());

    let mut impulse = vec![0.0f32; 1000];
    impulse[0] = 1.0;
    let request = serde_json::json!({ "phases": [{
        "id": "impulse", "sampleRate": 48000, "blockSize": 512,
        "input": [impulse.clone(), impulse],
    }]});
    let mut child = gedk()
        .args(["host", "process"])
        .arg(&bundle)
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    {
        use std::io::Write;
        let mut stdin = child.stdin.take().unwrap();
        stdin.write_all(request.to_string().as_bytes()).unwrap();
    }
    let out = child.wait_with_output().unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let processed: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    let result = &processed["results"][0];
    assert_eq!(result["id"], "impulse");
    assert_eq!(result["blocks"], 2);
    assert_eq!(result["channels"].as_array().unwrap().len(), 2);
    assert_eq!(result["channels"][0].as_array().unwrap().len(), 1000);
}

#[test]
fn commit_prints_the_full_source_commit() {
    let out = gedk().arg("--commit").output().unwrap();
    assert!(out.status.success());
    let text = String::from_utf8_lossy(&out.stdout);
    let commit = text
        .trim()
        .strip_prefix("commit: ")
        .expect("commit: <hash>");
    assert!(
        commit == "unknown"
            || (commit.len() == 40 && commit.chars().all(|c| c.is_ascii_hexdigit())),
        "{text}"
    );
    let version = gedk().arg("--version").output().unwrap();
    let short = String::from_utf8_lossy(&version.stdout);
    if commit != "unknown" {
        assert!(short.contains(&format!("({})", &commit[..7])), "{short}");
    }
}
