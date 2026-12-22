use gedk_platform::testing::{
    WINDOW_FLAG_BORDERLESS_BIT, WINDOW_FLAG_NO_FOCUS_BIT, WINDOW_FLAG_POPUP_BIT,
    WINDOW_FLAG_POPUP_WM_HINT_BIT, WINDOW_FLAG_RESIZE_DISABLED_BIT,
};
use gedk_platform::{
    AccessibilityMode, Backend, PlatformApp, PlatformConfig, PlatformError, Rect, WindowConfig,
    WindowFlags, WindowId,
};

#[test]
fn headless_lifecycle_singleton_and_window_validation() {
    // 1. Pre-bootstrap validation failures MUST NOT brick the process (return to UNINITIALIZED).
    // 1a. Foreign-OS backends must fail pre-bootstrap on every host OS.
    let foreign_backends: &[Backend] = if cfg!(target_os = "linux") {
        &[
            Backend::FreeBsd,
            Backend::MacOS,
            Backend::Windows,
            Backend::Android,
            Backend::Ios,
        ]
    } else if cfg!(target_os = "freebsd") {
        &[
            Backend::MacOS,
            Backend::Windows,
            Backend::Android,
            Backend::Ios,
        ]
    } else if cfg!(target_os = "macos") {
        &[
            Backend::Wayland,
            Backend::X11,
            Backend::FreeBsd,
            Backend::Windows,
            Backend::Android,
            Backend::Ios,
        ]
    } else if cfg!(target_os = "windows") {
        &[
            Backend::Wayland,
            Backend::X11,
            Backend::FreeBsd,
            Backend::MacOS,
            Backend::Android,
            Backend::Ios,
        ]
    } else if cfg!(target_os = "android") {
        &[
            Backend::Wayland,
            Backend::X11,
            Backend::FreeBsd,
            Backend::MacOS,
            Backend::Windows,
            Backend::Ios,
        ]
    } else if cfg!(target_os = "ios") {
        &[
            Backend::Wayland,
            Backend::X11,
            Backend::FreeBsd,
            Backend::MacOS,
            Backend::Windows,
            Backend::Android,
        ]
    } else {
        &[
            Backend::Wayland,
            Backend::X11,
            Backend::FreeBsd,
            Backend::MacOS,
            Backend::Windows,
            Backend::Android,
            Backend::Ios,
        ]
    };

    for &foreign in foreign_backends {
        let foreign_err = PlatformApp::new(PlatformConfig {
            backend: foreign,
            accessibility_mode: AccessibilityMode::Disabled,
            title: "foreign_backend_should_fail".to_string(),
            width: 320,
            height: 240,
            resizable: true,
            ..Default::default()
        })
        .expect_err("foreign-OS backend must fail before bootstrap");
        assert!(
            matches!(foreign_err, PlatformError::BackendUnavailable(_)),
            "expected BackendUnavailable for {foreign:?}, got {foreign_err:?}"
        );
    }

    // Disabled backends fail before connecting and leave initialization retryable.
    #[cfg(any(target_os = "linux", target_os = "freebsd"))]
    for (backend, enabled) in [
        (Backend::Wayland, cfg!(feature = "wayland")),
        (Backend::X11, cfg!(feature = "x11")),
    ] {
        if !enabled {
            let error = PlatformApp::new(PlatformConfig {
                backend,
                accessibility_mode: AccessibilityMode::Disabled,
                ..Default::default()
            })
            .expect_err("disabled backend must fail before bootstrap");
            assert!(
                matches!(error, PlatformError::BackendUnavailable(reason) if reason.contains("disabled"))
            );
        }
    }
    #[cfg(all(target_os = "linux", not(any(feature = "wayland", feature = "x11"))))]
    assert!(matches!(
        PlatformApp::new(PlatformConfig {
            backend: Backend::Auto,
            accessibility_mode: AccessibilityMode::Disabled,
            ..Default::default()
        }),
        Err(PlatformError::BackendUnavailable(_))
    ));

    // 1b. On Linux and FreeBSD, missing WAYLAND_DISPLAY pre-bootstrap failure MUST also restore UNINITIALIZED.
    #[cfg(any(target_os = "linux", target_os = "freebsd"))]
    {
        unsafe {
            std::env::remove_var("WAYLAND_DISPLAY");
        }
        let pre_err = PlatformApp::new(PlatformConfig {
            backend: Backend::Wayland,
            accessibility_mode: AccessibilityMode::Disabled,
            title: "should_fail".to_string(),
            width: 320,
            height: 240,
            resizable: true,
            ..Default::default()
        })
        .expect_err("Wayland with unset WAYLAND_DISPLAY should fail before bootstrap");
        assert!(
            matches!(pre_err, PlatformError::BackendUnavailable(_)),
            "expected BackendUnavailable, got {pre_err:?}"
        );
    }

    // 2. Subsequent Headless bootstrap succeeds cleanly!
    let a11y_mode = if cfg!(feature = "accessibility") {
        AccessibilityMode::Always
    } else {
        AccessibilityMode::Auto
    };
    let mut app = PlatformApp::new(PlatformConfig {
        backend: Backend::Headless,
        accessibility_mode: a11y_mode,
        title: "Primary Headless".to_string(),
        width: 640,
        height: 480,
        resizable: true,
        ..Default::default()
    })
    .expect("Headless init after pre-bootstrap error must succeed");

    assert_eq!(app.active_backend(), Backend::Headless);
    let m_app = app.window_metrics(WindowId::PRIMARY).unwrap();
    let m_win = app.primary_window().metrics().unwrap();
    assert_eq!(m_app, m_win);
    assert_eq!(m_app.physical_size, (640, 480));
    assert_eq!(m_app.logical_size, (640, 480));
    assert!((m_app.scale_factor - 1.0).abs() < 1e-4);
    assert_eq!(
        app.physical_size(WindowId::PRIMARY).unwrap(),
        m_app.physical_size
    );
    assert_eq!(
        app.logical_size(WindowId::PRIMARY).unwrap(),
        m_app.logical_size
    );
    assert!((app.scale_factor(WindowId::PRIMARY).unwrap() - m_app.scale_factor).abs() < 1e-4);

    // Verify coherent scaling via window_metrics / Window::metrics after scale override.
    app.testing()
        .set_headless_scale_factor(WindowId::PRIMARY, 1.5)
        .unwrap();
    let m_scaled = app.window_metrics(WindowId::PRIMARY).unwrap();
    assert_eq!(m_scaled, app.primary_window().metrics().unwrap());
    assert_eq!(m_scaled.logical_size, (640, 480));
    assert_eq!(m_scaled.physical_size, (960, 720));
    assert!((m_scaled.scale_factor - 1.5).abs() < 1e-4);
    app.testing()
        .set_headless_scale_factor(WindowId::PRIMARY, 1.0)
        .unwrap();

    // 3. Concurrent double-init returns AlreadyInitialized.
    let dup = PlatformApp::new(PlatformConfig {
        backend: Backend::Headless,
        accessibility_mode: AccessibilityMode::Disabled,
        title: "Duplicate".to_string(),
        width: 320,
        height: 240,
        resizable: false,
        ..Default::default()
    });
    assert!(
        matches!(dup, Err(PlatformError::AlreadyInitialized)),
        "expected AlreadyInitialized, got {dup:?}"
    );

    // 4. Primary window cannot be destroyed.
    assert!(matches!(
        app.destroy_window(WindowId::PRIMARY),
        Err(PlatformError::CannotDestroyPrimaryWindow)
    ));

    // 5. Popup validation: requires BOTH parent AND non-empty anchor.
    assert!(matches!(
        app.create_window(WindowConfig {
            title: "NoParent".to_string(),
            width: 200,
            height: 100,
            flags: WindowFlags::POPUP,
            parent: None,
            anchor: Some(Rect::new(10.0, 10.0, 80.0, 24.0)),
            ..Default::default()
        }),
        Err(PlatformError::InvalidWindowConfig(_))
    ));
    assert!(matches!(
        app.create_window(WindowConfig {
            title: "NoAnchor".to_string(),
            width: 200,
            height: 100,
            flags: WindowFlags::POPUP,
            parent: Some(WindowId::PRIMARY),
            anchor: None,
            ..Default::default()
        }),
        Err(PlatformError::InvalidWindowConfig(_))
    ));
    assert!(matches!(
        app.create_window(WindowConfig {
            title: "ZeroAnchor".to_string(),
            width: 200,
            height: 100,
            flags: WindowFlags::POPUP,
            parent: Some(WindowId::PRIMARY),
            anchor: Some(Rect::new(10.0, 10.0, 0.0, 24.0)),
            ..Default::default()
        }),
        Err(PlatformError::InvalidWindowConfig(_))
    ));

    // 6. Headless has no GLES3 framebuffer.
    assert!(matches!(
        app.make_current(WindowId::PRIMARY),
        Err(PlatformError::HeadlessNoFramebuffer)
    ));
    assert!(matches!(
        app.swap_buffers(WindowId::PRIMARY),
        Err(PlatformError::HeadlessNoFramebuffer)
    ));

    // 7. Create secondary normal window and secondary popup window with monotonic distinct IDs.
    let child1 = app
        .create_window(WindowConfig {
            title: "Secondary Normal".to_string(),
            width: 320,
            height: 200,
            flags: WindowFlags::empty(),
            parent: None,
            anchor: None,
            ..Default::default()
        })
        .expect("create secondary normal window");
    let popup_no_focus_anchor = Rect::new(20.0, 40.0, 100.0, 30.0);
    let popup = app
        .create_window(WindowConfig {
            title: "Secondary Popup".to_string(),
            width: 220,
            height: 120,
            flags: WindowFlags::POPUP | WindowFlags::NO_FOCUS,
            parent: Some(WindowId::PRIMARY),
            anchor: Some(popup_no_focus_anchor),
            ..Default::default()
        })
        .expect("create secondary popup window");

    let popup_focus_anchor = Rect::new(15.0, 25.0, 90.0, 28.0);
    let focus_popup = app
        .create_window(WindowConfig {
            title: "Focus Popup".to_string(),
            width: 180,
            height: 90,
            flags: WindowFlags::POPUP,
            parent: Some(WindowId::PRIMARY),
            anchor: Some(popup_focus_anchor),
            ..Default::default()
        })
        .expect("create focus-taking popup window");

    assert_ne!(child1, WindowId::PRIMARY);
    assert_ne!(popup, WindowId::PRIMARY);
    assert_ne!(focus_popup, WindowId::PRIMARY);
    assert_ne!(child1, popup);
    assert_ne!(popup, focus_popup);
    assert_eq!(app.physical_size(popup).unwrap(), (220, 120));
    app.set_window_title(child1, "Renamed Secondary").unwrap();
    app.set_ime_active(child1, true).unwrap();
    // Fractional coordinates and sub-pixel width test shared rounding and min-1 clamping.
    app.set_ime_rect(child1, Rect::new(5.6, 10.4, 0.2, 19.6))
        .unwrap();

    // Verify observable headless backend state for primary, secondary, focus popup, and no-focus popup.
    {
        let testing = app.testing();
        let primary_state = testing.headless_window_state(WindowId::PRIMARY).unwrap();
        assert_eq!(primary_state.title, "Primary Headless");
        assert_eq!(primary_state.width, 640);
        assert_eq!(primary_state.height, 480);
        assert!((primary_state.scale - 1.0).abs() < 1e-4);
        assert_eq!(primary_state.ds_flags, 0);
        assert_eq!(primary_state.parent, None);
        assert_eq!(primary_state.anchor, None);
        assert!(primary_state.focused);
        assert!(!primary_state.ime_active);
        assert_eq!(primary_state.ime_rect, (0, 0, 0, 0));
        assert!(primary_state.vsync_enabled);

        let child_state = testing.headless_window_state(child1).unwrap();
        assert_eq!(child_state.title, "Renamed Secondary");
        assert_eq!(child_state.width, 320);
        assert_eq!(child_state.height, 200);
        assert_eq!(child_state.ds_flags, WINDOW_FLAG_RESIZE_DISABLED_BIT);
        assert_eq!(child_state.parent, None);
        assert_eq!(child_state.anchor, None);
        assert!(child_state.focused);
        assert!(child_state.ime_active);
        assert_eq!(child_state.ime_rect, (6, 10, 1, 20));
        assert!(child_state.vsync_enabled);

        let focus_popup_state = testing.headless_window_state(focus_popup).unwrap();
        assert_eq!(focus_popup_state.title, "Focus Popup");
        assert_eq!(
            focus_popup_state.ds_flags,
            WINDOW_FLAG_RESIZE_DISABLED_BIT | WINDOW_FLAG_POPUP_BIT | WINDOW_FLAG_POPUP_WM_HINT_BIT
        );
        assert!(focus_popup_state.focused);
        assert_eq!(focus_popup_state.parent, Some(WindowId::PRIMARY));
        assert_eq!(focus_popup_state.anchor, Some(popup_focus_anchor));

        let no_focus_popup_state = testing.headless_window_state(popup).unwrap();
        assert_eq!(no_focus_popup_state.title, "Secondary Popup");
        assert_eq!(
            no_focus_popup_state.ds_flags,
            WINDOW_FLAG_RESIZE_DISABLED_BIT
                | WINDOW_FLAG_POPUP_WM_HINT_BIT
                | WINDOW_FLAG_NO_FOCUS_BIT
                | WINDOW_FLAG_BORDERLESS_BIT
        );
        assert_eq!(no_focus_popup_state.ds_flags & WINDOW_FLAG_POPUP_BIT, 0);
        assert!(!no_focus_popup_state.focused);
        assert_eq!(no_focus_popup_state.parent, Some(WindowId::PRIMARY));
        assert_eq!(no_focus_popup_state.anchor, Some(popup_no_focus_anchor));
    }

    // Headless vsync policy: default true, per-window round-trip & independence.
    assert!(app.vsync(WindowId::PRIMARY).unwrap());
    assert!(app.primary_window().vsync().unwrap());
    assert!(app.vsync(child1).unwrap());
    app.set_vsync(WindowId::PRIMARY, false).unwrap();
    assert!(!app.vsync(WindowId::PRIMARY).unwrap());
    assert!(!app.primary_window().vsync().unwrap());
    assert!(
        !app.testing()
            .headless_window_state(WindowId::PRIMARY)
            .unwrap()
            .vsync_enabled
    );
    assert!(
        app.vsync(child1).unwrap(),
        "Headless secondary window vsync must stay independent of primary"
    );
    app.window(child1).set_vsync(false).unwrap();
    assert!(!app.vsync(child1).unwrap());
    app.set_vsync(WindowId::PRIMARY, true).unwrap();
    assert!(app.vsync(WindowId::PRIMARY).unwrap());
    assert!(!app.vsync(child1).unwrap());

    // Destroy secondary windows and verify stale ID rejection.
    app.destroy_window(focus_popup)
        .expect("destroy focus_popup");
    app.destroy_window(popup).expect("destroy popup");
    assert!(matches!(
        app.physical_size(popup),
        Err(PlatformError::InvalidWindow(_))
    ));
    assert!(matches!(
        app.destroy_window(popup),
        Err(PlatformError::InvalidWindow(_))
    ));
    app.destroy_window(child1).expect("destroy child1");

    // 8. Drop PlatformApp and verify post-drop re-init returns AlreadyShutDown.
    drop(app);
    let after = PlatformApp::new(PlatformConfig {
        backend: Backend::Headless,
        accessibility_mode: AccessibilityMode::Disabled,
        title: "AfterDrop".to_string(),
        width: 320,
        height: 240,
        resizable: false,
        ..Default::default()
    });
    assert!(
        matches!(after, Err(PlatformError::AlreadyShutDown)),
        "expected AlreadyShutDown after drop, got {after:?}"
    );
}
