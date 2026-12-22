#![cfg(not(feature = "accessibility"))]

use gedk_platform::{
    AccessibilityElementId, AccessibilityMode, AccessibilityRole, Backend, Event, PlatformApp,
    PlatformConfig, PlatformError, Rect, WindowId,
};

#[test]
fn no_accessibility_feature_rejects_always_and_runs_auto_cleanly() {
    // 1. AccessibilityMode::Always fails pre-bootstrap with AccessibilityUnavailable,
    //    restoring singleton state back to UNINITIALIZED.
    let err = PlatformApp::new(PlatformConfig {
        backend: Backend::Headless,
        accessibility_mode: AccessibilityMode::Always,
        title: "A11y Always Rejected".to_string(),
        width: 320,
        height: 240,
        resizable: true,
        ..Default::default()
    })
    .expect_err("Always mode must fail when compiled without `accessibility` feature");
    assert!(
        matches!(err, PlatformError::AccessibilityUnavailable),
        "expected AccessibilityUnavailable, got {err:?}"
    );

    // 2. Subsequent AccessibilityMode::Auto succeeds in the SAME process.
    let mut app = PlatformApp::new(PlatformConfig {
        backend: Backend::Headless,
        accessibility_mode: AccessibilityMode::Auto,
        title: "A11y Feature Off Auto".to_string(),
        width: 640,
        height: 480,
        resizable: true,
        ..Default::default()
    })
    .expect("Auto mode must succeed after pre-bootstrap AccessibilityUnavailable");

    assert_eq!(app.accessibility_mode(), AccessibilityMode::Auto);
    assert!(!app.is_accessibility_supported());
    assert!(!app.is_screen_reader_active());

    // 3. Precedence without `accessibility` feature:
    //    Invalid window ID returns InvalidWindow(exact_id) BEFORE AccessibilityUnavailable / commit no-op.
    {
        let mut bad_tree = app.accessibility_tree(WindowId(888));
        assert!(matches!(
            bad_tree.root(),
            Err(PlatformError::InvalidWindow(888))
        ));
        assert!(matches!(
            bad_tree.create_element(AccessibilityRole::Button),
            Err(PlatformError::InvalidWindow(888))
        ));
        assert!(matches!(
            bad_tree.set_name(AccessibilityElementId(1), "Ignored"),
            Err(PlatformError::InvalidWindow(888))
        ));
        assert!(matches!(
            bad_tree.commit(),
            Err(PlatformError::InvalidWindow(888))
        ));
    }

    //    Valid window ID: commit() is a safe Ok(()) no-op, while tree queries/mutations
    //    return AccessibilityUnavailable BEFORE any element lookup.
    {
        let mut tree = app.accessibility_tree(WindowId::PRIMARY);
        tree.commit()
            .expect("commit() must be a safe no-op without `accessibility` feature");
        assert!(matches!(
            tree.root(),
            Err(PlatformError::AccessibilityUnavailable)
        ));
        assert!(matches!(
            tree.create_element(AccessibilityRole::Button),
            Err(PlatformError::AccessibilityUnavailable)
        ));
        assert!(matches!(
            tree.set_name(AccessibilityElementId(1), "Ignored"),
            Err(PlatformError::AccessibilityUnavailable)
        ));
        assert!(matches!(
            tree.set_bounds(AccessibilityElementId(1), Rect::new(0.0, 0.0, 10.0, 10.0)),
            Err(PlatformError::AccessibilityUnavailable)
        ));
    }

    // 4. Scale-change polling still works cleanly without AccessKit compiled in.
    app.testing()
        .set_headless_scale_factor(WindowId::PRIMARY, 2.0)
        .expect("set_headless_scale_factor");
    let events = app.poll_events().expect("poll_events");
    assert!(
        events.iter().any(|ev| matches!(
            ev,
            Event::WindowScaleChanged {
                window_id,
                scale_factor,
                ..
            } if *window_id == WindowId::PRIMARY && (*scale_factor - 2.0).abs() < 1e-4
        )),
        "expected WindowScaleChanged event without accessibility feature, got {events:?}"
    );
}
