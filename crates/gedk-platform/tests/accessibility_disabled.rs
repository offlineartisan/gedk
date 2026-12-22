use gedk_platform::{
    AccessibilityElementId, AccessibilityMode, AccessibilityRole, Backend, PlatformApp,
    PlatformConfig, PlatformError, Rect, WindowConfig, WindowFlags, WindowId,
};

#[test]
fn accessibility_disabled_mode_has_zero_a11y_support() {
    let mut app = PlatformApp::new(PlatformConfig {
        backend: Backend::Headless,
        accessibility_mode: AccessibilityMode::Disabled,
        title: "A11y Disabled".to_string(),
        width: 400,
        height: 300,
        resizable: false,
        ..Default::default()
    })
    .expect("init headless with Disabled accessibility");

    assert_eq!(app.accessibility_mode(), AccessibilityMode::Disabled);
    assert!(!app.is_accessibility_supported());
    assert!(!app.is_screen_reader_active());

    // Precedence in Disabled mode:
    // 1. Invalid window ID fails with InvalidWindow(exact_id) BEFORE AccessibilityError / commit no-op.
    let bad_win = WindowId(777);
    {
        let mut bad_tree = app.accessibility_tree(bad_win);
        assert!(matches!(
            bad_tree.root(),
            Err(PlatformError::InvalidWindow(777))
        ));
        assert!(matches!(
            bad_tree.create_element(AccessibilityRole::Button),
            Err(PlatformError::InvalidWindow(777))
        ));
        assert!(matches!(
            bad_tree.set_name(AccessibilityElementId(9999), "Ignored"),
            Err(PlatformError::InvalidWindow(777))
        ));
        assert!(matches!(
            bad_tree.commit(),
            Err(PlatformError::InvalidWindow(777))
        ));
    }

    // 2. Valid window ID: commit() is a safe Ok(()) no-op, while other fallible calls return
    //    AccessibilityError (when feature enabled) or AccessibilityUnavailable (when feature off)
    //    BEFORE element lookup (even with bogus element IDs).
    let expect_disabled_err = |res: gedk_platform::Result<()>| {
        if cfg!(feature = "accessibility") {
            assert!(
                matches!(res, Err(PlatformError::AccessibilityError(_))),
                "expected AccessibilityError, got {res:?}"
            );
        } else {
            assert!(
                matches!(res, Err(PlatformError::AccessibilityUnavailable)),
                "expected AccessibilityUnavailable, got {res:?}"
            );
        }
    };
    {
        let mut tree = app.accessibility_tree(WindowId::PRIMARY);
        tree.commit()
            .expect("commit() must be a safe no-op in Disabled mode");
        expect_disabled_err(tree.root().map(|_| ()));
        expect_disabled_err(tree.create_element(AccessibilityRole::Button).map(|_| ()));
        expect_disabled_err(tree.set_name(AccessibilityElementId(9999), "Ignored"));
        expect_disabled_err(tree.free_element(AccessibilityElementId(9999)));
    }

    let popup = app
        .create_window(WindowConfig {
            title: "Popup".to_string(),
            width: 150,
            height: 80,
            flags: WindowFlags::POPUP | WindowFlags::NO_FOCUS,
            parent: Some(WindowId::PRIMARY),
            anchor: Some(Rect::new(10.0, 10.0, 40.0, 20.0)),
            ..Default::default()
        })
        .expect("create popup under Disabled accessibility");

    let events = app.poll_events().expect("poll events");
    assert!(events.is_empty());
    app.destroy_window(popup).expect("destroy popup");
}
