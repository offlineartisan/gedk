//! Devices whose panel is a Rust gedk view: `gedk-fx plugin build` finds `<entry>.panel.rs`
//! beside the entry, writes the `params` module the panel names its controls with, and builds
//! a plug-in whose editor hosts the panel.

mod common;

use std::path::Path;
use std::process::Command;

use common::{examples_dir, shared_cache_dir};
use gedk_fx_compiler::{FsModules, MemoryModules};
use gedk_fx_plugin::{
    CrateGenConfig, GenerationMode, PluginBuildError, PluginBuildRequest, build_plugin,
    runtime_crate_dir,
};

fn library_request(entry: &str, out: &Path) -> PluginBuildRequest {
    let mut req = PluginBuildRequest::new(entry, out);
    req.mode = GenerationMode::Library;
    let mut config = CrateGenConfig::for_mode(GenerationMode::Library, runtime_crate_dir());
    // The generated crate sits under this workspace's `target/`: keep it out of the workspace.
    config.emit_workspace_table = true;
    req.crate_config = Some(config);
    req
}

fn cargo_check(crate_dir: &Path) {
    let cargo = std::env::var_os("CARGO").unwrap_or_else(|| "cargo".into());
    let lock = crate_dir.join("Cargo.lock");
    if !lock.exists() {
        let workspace_lock = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../Cargo.lock");
        std::fs::copy(workspace_lock, &lock).expect("copy Cargo.lock");
    }
    let output = Command::new(cargo)
        .args(["check", "--quiet", "--manifest-path"])
        .arg(crate_dir.join("Cargo.toml"))
        .env("CARGO_TARGET_DIR", shared_cache_dir().join("cargo-target"))
        .output()
        .expect("run cargo check");
    assert!(
        output.status.success(),
        "cargo check of {} failed:\n{}",
        crate_dir.display(),
        String::from_utf8_lossy(&output.stderr)
    );
}

#[test]
fn example_panels_generate_params_and_compile() {
    let modules = FsModules::new(examples_dir());
    for (entry, constants) in [
        (
            "gain_panel.gedk",
            &[
                "pub const GAIN_DB: ParamId = ParamId(0);",
                "pub const PAN: ParamId = ParamId(1);",
                "pub const MUTE: ParamId = ParamId(2);",
                "pub const PEAK_L: MeterId = MeterId(0);",
                "pub const PEAK_R: MeterId = MeterId(1);",
                "pub const HOLD_PEAK: MeterId = MeterId(2);",
            ][..],
        ),
        (
            "mode_panel.gedk",
            &[
                "pub const MODE: ParamId = ParamId(0);",
                "pub const CABINET: ParamId = ParamId(1);",
            ][..],
        ),
    ] {
        let out = tempfile::tempdir().expect("tempdir");
        let built = build_plugin(&library_request(entry, out.path()), &modules)
            .unwrap_or_else(|e| panic!("{entry}: {e}"));

        let lib_rs = std::fs::read_to_string(built.crate_dir.join("src/lib.rs")).unwrap();
        for c in constants {
            assert!(lib_rs.contains(c), "{entry}: missing `{c}` in\n{lib_rs}");
        }
        assert!(lib_rs.contains("Some(gedk_fx_ui::PanelSpec::of::<panel::Panel>())"));
        assert!(lib_rs.contains("Some(<panel::Panel as gedk_fx_ui::DevicePanel>::SIZE)"));
        let panel = std::fs::read_to_string(built.crate_dir.join("src/panel.rs")).unwrap();
        let source = std::fs::read_to_string(
            examples_dir().join(entry.replace(".gedk", ".panel.rs")),
        )
        .unwrap();
        assert_eq!(panel, source);

        let toml = std::fs::read_to_string(built.crate_dir.join("Cargo.toml")).unwrap();
        assert!(toml.contains("features = [\"gedk\"]"), "{toml}");
        assert!(toml.contains("gedk-fx-ui = "), "{toml}");

        cargo_check(&built.crate_dir);
    }
}

#[test]
fn a_device_cannot_have_both_gfx_and_a_rust_panel() {
    let mut modules = MemoryModules::new();
    modules.insert(
        "fx.gedk",
        "import { Box } from \"studio-ui-react\";\n\
         import { createPlugin } from \"gedk/std\";\n\
         function Both() {\n\
           return <Box width={10} height={10} />;\n\
         }\n\
         export default createPlugin(Both, { name: \"Both\" });\n",
    );
    modules.insert("fx.panel.rs", "pub struct Panel;\n");
    let out = tempfile::tempdir().expect("tempdir");
    match build_plugin(&library_request("fx.gedk", out.path()), &modules) {
        Err(PluginBuildError::Tool(msg)) => {
            assert!(msg.contains("both a `gfx()` section and a Rust panel"), "{msg}")
        }
        other => panic!("expected a conflict, got {:?}", other.map(|b| b.crate_dir)),
    }
}
