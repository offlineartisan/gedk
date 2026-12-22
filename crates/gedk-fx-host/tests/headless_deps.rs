use std::process::Command;

#[test]
fn headless_gedk_fx_host_has_no_web_server_or_image_dependencies() {
    let manifest_dir = env!("CARGO_MANIFEST_DIR");
    let output = Command::new(env!("CARGO"))
        .args([
            "tree",
            "-p",
            "gedk-fx-host",
            "--no-default-features",
            "-e",
            "normal",
        ])
        .current_dir(manifest_dir)
        .output()
        .expect("run cargo tree for headless gedk-fx-host");

    assert!(
        output.status.success(),
        "cargo tree failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );

    let tree = String::from_utf8_lossy(&output.stdout);
    for forbidden in [
        "axum",
        "tokio",
        "futures-util",
        "png ",
        "gedk-fx-compare",
        "rfd ",
    ] {
        assert!(
            !tree.contains(forbidden),
            "headless gedk-fx-host must not depend on `{}`:\n{tree}",
            forbidden.trim()
        );
    }
}

#[test]
fn gedk_fx_audio_has_no_web_server_image_or_dynamic_loader_dependencies() {
    let manifest_dir = env!("CARGO_MANIFEST_DIR");
    let output = Command::new(env!("CARGO"))
        .args(["tree", "-p", "gedk-fx-audio", "-e", "normal"])
        .current_dir(manifest_dir)
        .output()
        .expect("run cargo tree for gedk-fx-audio");

    assert!(
        output.status.success(),
        "cargo tree failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );

    let tree = String::from_utf8_lossy(&output.stdout);
    for forbidden in [
        "axum",
        "tokio",
        "futures-util",
        "png ",
        "gedk-fx-compare",
        "rfd ",
        "libloading",
    ] {
        assert!(
            !tree.contains(forbidden),
            "gedk-fx-audio must not depend on `{}`:\n{tree}",
            forbidden.trim()
        );
    }
}
