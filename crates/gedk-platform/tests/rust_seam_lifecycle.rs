use accesskit::{Action, ActionRequest, NodeId, TreeId};
use gedk_platform::*;

#[test]
fn rust_seam_lifecycle() {
    if std::env::var_os("OKIT_RUST_LIFECYCLE_CHILD").is_none() {
        assert!(
            std::process::Command::new(std::env::current_exe().unwrap())
                .args(["--exact", "rust_seam_lifecycle", "--nocapture"])
                .env("OKIT_RUST_LIFECYCLE_CHILD", "1")
                .env("GEDK_IMPL", "headless=rust,a11y=rust")
                .status()
                .unwrap()
                .success()
        );
        return;
    }
    let mut app = PlatformApp::new(PlatformConfig {
        backend: Backend::Headless,
        accessibility_mode: AccessibilityMode::Always,
        ..Default::default()
    })
    .unwrap();
    let child = app
        .create_window(WindowConfig {
            title: "external child".into(),
            ..Default::default()
        })
        .unwrap();
    let button = {
        let mut tree = app.accessibility_tree(child);
        let root = tree.root().unwrap();
        let button = tree
            .create_sub_element(root, AccessibilityRole::Button, None)
            .unwrap();
        tree.add_action(button, AccessibilityActionKind::Click)
            .unwrap();
        tree.commit().unwrap();
        button
    };
    app.testing()
        .simulate_accessibility_activation(child)
        .unwrap();
    assert!(app.is_screen_reader_active());
    let request = || ActionRequest {
        action: Action::Click,
        target_tree: TreeId::ROOT,
        target_node: NodeId(button.0),
        data: None,
    };
    app.testing()
        .inject_accessibility_action_request(child, request(), false)
        .unwrap();
    app.wait_events(None).unwrap();
    app.wait_events(None).unwrap();
    let events = app.poll_events().unwrap();
    assert!(events.iter().any(|event| matches!(event, Event::AccessibilityAction { window_id, target, .. } if *window_id == child && *target == button)));
    app.testing()
        .inject_accessibility_action_request(child, request(), false)
        .unwrap();
    app.testing()
        .simulate_foreign_parent_destroyed(child)
        .unwrap();
    assert!(!app.is_screen_reader_active());
    assert!(app.window_title(child).is_none());
    assert!(
        app.accessibility_tree(child)
            .inspect_consumer_tree(|_| ())
            .is_err()
    );
    let events = app.poll_events().unwrap();
    assert!(
        events.iter().any(
            |event| matches!(event, Event::WindowDestroyed { window_id } if *window_id == child)
        )
    );
    assert!(!events.iter().any(
        |event| matches!(event, Event::AccessibilityAction { window_id, .. } if *window_id == child)
    ));
    app.destroy_window(child).unwrap();
}
