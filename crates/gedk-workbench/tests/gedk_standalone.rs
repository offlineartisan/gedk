//! Verifies that GEDK boots directly into the standalone Workbench.

use std::path::PathBuf;

use gedk::prelude::*;
use gedk::testing::TestApp;
use gedk_workbench::ui::theme::btv_theme;
use gedk_workbench::ui::{bind_desk_keys, DeskAppView};

#[test]
fn resolves_workspace_gedk() {
    let manifest_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let expected = manifest_dir
        .parent()
        .and_then(|p| p.parent())
        .expect("crates/gedk-workbench should sit two levels below workspace root")
        .to_path_buf();
    let resolved = gedk::default_gedk_source_dir()
        .expect("default_gedk_source_dir should resolve");
    assert_eq!(
        std::fs::canonicalize(&resolved).unwrap_or(resolved.clone()),
        std::fs::canonicalize(&expected).unwrap_or(expected),
        "gedk-workbench should resolve gedk from the workspace root"
    );
    assert!(
        resolved.join("crates").join("gedk").join("Cargo.toml").is_file(),
        "resolved gedk source dir should contain crates/gedk/Cargo.toml"
    );
}

#[test]
fn starts_in_workbench_with_controls_visible() {
    let temp_data = std::env::temp_dir().join(format!(
        "gedk-standalone-test-{}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&temp_data);

    let data_for_view = temp_data.clone();
    let mut win = TestApp::open_window(1280.0, 800.0, move |app| {
        app.set_theme(btv_theme(true, false));
        bind_desk_keys(app);
        app.new_entity(|cx| {
            let mut desk = DeskAppView::new_headless(cx);
            desk.set_workbench_data_dir(data_for_view);
            desk
        })
    });

    win.force_draw();

    // Workbench controls render immediately.
    win.assert_has_node(AccessibilityRole::Button, "Chat");
    win.assert_has_node(AccessibilityRole::Button, "Tools");
    win.assert_has_node(AccessibilityRole::Region, "App conversation");
    assert!(win.find_by_name("Build right here").is_none());
    assert!(win.find_by_name("Inspect").is_none());
    win.assert_has_node(AccessibilityRole::Button, "Actions");
    win.assert_has_node(AccessibilityRole::Button, "Apps");
    win.assert_has_node(AccessibilityRole::Button, "Import folder");
    win.assert_has_node(AccessibilityRole::Button, "Zoom");

    // Legacy top nav controls must not appear.
    for hidden_nav in ["btv", "Home Page", "Conduit Map", "Workflows", "Dev panel"] {
        assert!(
            win.find_by_name(hidden_nav).is_none(),
            "legacy top nav control `{hidden_nav}` should not appear"
        );
    }

    win.update_root(|desk, cx| desk.shutdown(cx));
    let _ = std::fs::remove_dir_all(&temp_data);
}
