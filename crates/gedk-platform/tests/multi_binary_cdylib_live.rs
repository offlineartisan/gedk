use std::ffi::c_void;
use std::path::{Path, PathBuf};
use std::process::Command;

struct LoadedPlugin {
    _lib: libloading::Library,
    init: unsafe extern "C" fn(i32, bool, bool) -> *mut c_void,
    open_editor: unsafe extern "C" fn(*mut c_void, u32, u32) -> i32,
    render_and_verify: unsafe extern "C" fn(*mut c_void, i32, f32, f32, f32) -> i32,
    close_editor: unsafe extern "C" fn(*mut c_void, i32) -> i32,
    shutdown: unsafe extern "C" fn(*mut c_void) -> i32,
}

impl LoadedPlugin {
    fn load(path: &Path) -> Self {
        let lib = unsafe { libloading::Library::new(path) }
            .unwrap_or_else(|err| panic!("failed to load cdylib {}: {err}", path.display()));
        unsafe {
            Self {
                init: *lib.get(b"okit_plugin_init\0").expect("okit_plugin_init"),
                open_editor: *lib
                    .get(b"okit_plugin_open_editor\0")
                    .expect("okit_plugin_open_editor"),
                render_and_verify: *lib
                    .get(b"okit_plugin_render_and_verify\0")
                    .expect("okit_plugin_render_and_verify"),
                close_editor: *lib
                    .get(b"okit_plugin_close_editor\0")
                    .expect("okit_plugin_close_editor"),
                shutdown: *lib
                    .get(b"okit_plugin_shutdown\0")
                    .expect("okit_plugin_shutdown"),
                _lib: lib,
            }
        }
    }
}

fn cdylib_filename(crate_name: &str) -> String {
    if cfg!(target_os = "windows") {
        format!("{crate_name}.dll")
    } else if cfg!(target_os = "macos") {
        format!("lib{crate_name}.dylib")
    } else {
        format!("lib{crate_name}.so")
    }
}

fn main() {
    multi_binary_cdylib_live_gl_isolation_and_reopen();
}

fn multi_binary_cdylib_live_gl_isolation_and_reopen() {
    #[cfg(target_os = "linux")]
    {
        let has_display = std::env::var_os("WAYLAND_DISPLAY").is_some_and(|v| !v.is_empty())
            || std::env::var_os("DISPLAY").is_some_and(|v| !v.is_empty());
        if !has_display {
            eprintln!(
                "skipping multi_binary_cdylib_live: neither WAYLAND_DISPLAY nor DISPLAY is set"
            );
            return;
        }
    }

    let manifest_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let repo_root = manifest_dir
        .parent()
        .and_then(|p| p.parent())
        .expect("repo root");
    let fixture_manifest = repo_root.join("tests/multi_binary_plugins/Cargo.toml");
    if !fixture_manifest.is_file() {
        eprintln!(
            "skipping multi_binary_cdylib_live: fixture manifest {} not present",
            fixture_manifest.display()
        );
        return;
    }
    let target_dir = repo_root.join("target/multi-binary-plugins");

    let cargo = std::env::var("CARGO").unwrap_or_else(|_| "cargo".to_string());
    let mut build_cmd = Command::new(&cargo);
    build_cmd
        .arg("build")
        .arg("--manifest-path")
        .arg(&fixture_manifest)
        .arg("--target-dir")
        .arg(&target_dir);
    if !cfg!(feature = "accessibility") {
        build_cmd.arg("--no-default-features");
    }
    let status = build_cmd
        .status()
        .expect("invoke cargo build for multi-binary cdylib fixtures");
    assert!(
        status.success(),
        "building multi-binary cdylib fixtures failed: {status}"
    );

    let out_dir = target_dir.join("debug");
    let path_a = out_dir.join(cdylib_filename("okit_test_plugin_a"));
    let path_b = out_dir.join(cdylib_filename("okit_test_plugin_b"));
    assert!(path_a.is_file(), "missing {}", path_a.display());
    assert!(path_b.is_file(), "missing {}", path_b.display());

    // Load two separately linked copies of gedk-platform into one host process on the same thread.
    let plugin_a = LoadedPlugin::load(&path_a);
    let plugin_b = LoadedPlugin::load(&path_b);

    // Boot both binaries with PrimaryWindowMode::Hidden (backend 0 = Backend::Auto).
    let ctx_a = unsafe { (plugin_a.init)(0, true, false) };
    assert!(!ctx_a.is_null(), "plugin_a init failed");
    let ctx_b = unsafe { (plugin_b.init)(0, true, false) };
    assert!(!ctx_b.is_null(), "plugin_b init failed");

    // Open secondary editors from both binaries simultaneously.
    let win_a1 = unsafe { (plugin_a.open_editor)(ctx_a, 240, 180) };
    assert!(win_a1 > 0, "plugin_a open_editor failed: {win_a1}");
    let win_b1 = unsafe { (plugin_b.open_editor)(ctx_b, 240, 180) };
    assert!(win_b1 > 0, "plugin_b open_editor failed: {win_b1}");

    // Interleave GL rendering & readback across both binaries on the same thread.
    // Distinct colors verify each binary rebinds its own EGL/WGL/CGL context + surface live.
    for i in 0..4 {
        let ra = unsafe { (plugin_a.render_and_verify)(ctx_a, win_a1, 0.90, 0.15, 0.15) };
        assert_eq!(ra, 0, "plugin_a interleaved render #{i} failed: {ra}");
        let rb = unsafe { (plugin_b.render_and_verify)(ctx_b, win_b1, 0.15, 0.85, 0.25) };
        assert_eq!(rb, 0, "plugin_b interleaved render #{i} failed: {rb}");
    }

    // Close plugin_a's editor down to zero open editors, render plugin_b, then reopen plugin_a.
    assert_eq!(unsafe { (plugin_a.close_editor)(ctx_a, win_a1) }, 0);
    assert_eq!(
        unsafe { (plugin_b.render_and_verify)(ctx_b, win_b1, 0.15, 0.40, 0.90) },
        0
    );
    let win_a2 = unsafe { (plugin_a.open_editor)(ctx_a, 260, 190) };
    assert!(win_a2 > 0, "plugin_a reopen failed: {win_a2}");

    // Close plugin_b's editor down to zero open editors, render plugin_a, then reopen plugin_b.
    assert_eq!(unsafe { (plugin_b.close_editor)(ctx_b, win_b1) }, 0);
    assert_eq!(
        unsafe { (plugin_a.render_and_verify)(ctx_a, win_a2, 0.95, 0.75, 0.15) },
        0
    );
    let win_b2 = unsafe { (plugin_b.open_editor)(ctx_b, 260, 190) };
    assert!(win_b2 > 0, "plugin_b reopen failed: {win_b2}");

    // Interleave again across both reopened editors.
    for i in 0..3 {
        let ra = unsafe { (plugin_a.render_and_verify)(ctx_a, win_a2, 0.85, 0.20, 0.80) };
        assert_eq!(ra, 0, "plugin_a post-reopen render #{i} failed: {ra}");
        let rb = unsafe { (plugin_b.render_and_verify)(ctx_b, win_b2, 0.20, 0.80, 0.85) };
        assert_eq!(rb, 0, "plugin_b post-reopen render #{i} failed: {rb}");
    }

    // Close all editors down to zero, then shut down both binaries (exercises Renderer2D::drop
    // with zero open editors in PrimaryWindowMode::Hidden).
    assert_eq!(unsafe { (plugin_a.close_editor)(ctx_a, win_a2) }, 0);
    assert_eq!(unsafe { (plugin_b.close_editor)(ctx_b, win_b2) }, 0);
    assert_eq!(unsafe { (plugin_a.shutdown)(ctx_a) }, 0);
    assert_eq!(unsafe { (plugin_b.shutdown)(ctx_b) }, 0);
}
