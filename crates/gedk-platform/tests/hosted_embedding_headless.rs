use gedk_platform::{
    AccessibilityMode, Backend, Event, ForeignParent, PlatformApp, PlatformConfig, PlatformError,
    PrimaryWindowMode, Rect, WindowConfig, WindowFlags, WindowId,
};

fn assert_invalid_window<T: std::fmt::Debug>(
    res: gedk_platform::Result<T>,
    expected: WindowId,
    label: &str,
) {
    assert!(
        matches!(res, Err(PlatformError::InvalidWindow(id)) if id == expected.raw()),
        "{label}: expected Err(InvalidWindow({})), got {res:?}",
        expected.raw()
    );
}

#[test]
fn hosted_embedding_hidden_primary_resize_and_external_destroy_contract() {
    let a11y_mode = if cfg!(feature = "accessibility") {
        AccessibilityMode::Always
    } else {
        AccessibilityMode::Disabled
    };

    let mut app = PlatformApp::new(PlatformConfig {
        backend: Backend::Headless,
        accessibility_mode: a11y_mode,
        app_id: None,
        title: "Hosted Daemon Primary".to_string(),
        width: 320,
        height: 240,
        resizable: true,
        primary_window_mode: PrimaryWindowMode::Hidden,
        host_pumped: true,
    })
    .expect("PlatformApp::new(Backend::Headless, PrimaryWindowMode::Hidden)");

    assert_eq!(app.active_backend(), Backend::Headless);
    assert_eq!(app.primary_window_mode(), PrimaryWindowMode::Hidden);
    assert!(app.is_host_pumped());

    // Every operation targeting WindowId::PRIMARY must fail explicitly while hidden.
    assert_invalid_window(
        app.make_current(WindowId::PRIMARY),
        WindowId::PRIMARY,
        "make_current(PRIMARY)",
    );
    assert_invalid_window(
        app.swap_buffers(WindowId::PRIMARY),
        WindowId::PRIMARY,
        "swap_buffers(PRIMARY)",
    );
    assert_invalid_window(
        app.set_window_title(WindowId::PRIMARY, "nope"),
        WindowId::PRIMARY,
        "set_window_title(PRIMARY)",
    );
    assert_invalid_window(
        app.set_window_size(WindowId::PRIMARY, 400, 300),
        WindowId::PRIMARY,
        "set_window_size(PRIMARY)",
    );
    assert_invalid_window(
        app.window_metrics(WindowId::PRIMARY),
        WindowId::PRIMARY,
        "window_metrics(PRIMARY)",
    );
    assert_invalid_window(
        app.set_vsync(WindowId::PRIMARY, false),
        WindowId::PRIMARY,
        "set_vsync(PRIMARY)",
    );
    assert_invalid_window(
        app.vsync(WindowId::PRIMARY),
        WindowId::PRIMARY,
        "vsync(PRIMARY)",
    );
    assert_invalid_window(
        app.set_ime_active(WindowId::PRIMARY, true),
        WindowId::PRIMARY,
        "set_ime_active(PRIMARY)",
    );
    assert_invalid_window(
        app.set_ime_rect(WindowId::PRIMARY, Rect::new(0.0, 0.0, 2.0, 16.0)),
        WindowId::PRIMARY,
        "set_ime_rect(PRIMARY)",
    );
    assert!(matches!(
        app.destroy_window(WindowId::PRIMARY),
        Err(PlatformError::CannotDestroyPrimaryWindow)
    ));
    assert!(matches!(
        app.create_window(WindowConfig {
            title: "child-of-hidden-primary".to_string(),
            width: 200,
            height: 150,
            parent: Some(WindowId::PRIMARY),
            ..Default::default()
        }),
        Err(PlatformError::InvalidWindowConfig(_))
    ));
    #[cfg(feature = "accessibility")]
    {
        let mut tree = app.accessibility_tree(WindowId::PRIMARY);
        assert_invalid_window(tree.root(), WindowId::PRIMARY, "a11y root(PRIMARY)");
        assert_invalid_window(tree.commit(), WindowId::PRIMARY, "a11y commit(PRIMARY)");
    }

    // ForeignParent validation errors.
    assert!(matches!(
        app.create_window(WindowConfig {
            title: "null-x11".to_string(),
            foreign_parent: Some(ForeignParent::X11(0)),
            ..Default::default()
        }),
        Err(PlatformError::InvalidWindowConfig(_))
    ));
    assert!(matches!(
        app.create_window(WindowConfig {
            title: "null-win32".to_string(),
            foreign_parent: Some(ForeignParent::Win32(std::ptr::null_mut())),
            ..Default::default()
        }),
        Err(PlatformError::InvalidWindowConfig(_))
    ));
    assert!(matches!(
        app.create_window(WindowConfig {
            title: "null-appkit".to_string(),
            foreign_parent: Some(ForeignParent::AppKit(std::ptr::null_mut())),
            ..Default::default()
        }),
        Err(PlatformError::InvalidWindowConfig(_))
    ));
    assert!(matches!(
        app.create_window(WindowConfig {
            title: "popup-with-foreign-parent".to_string(),
            flags: WindowFlags::POPUP,
            foreign_parent: Some(ForeignParent::X11(0x1111)),
            ..Default::default()
        }),
        Err(PlatformError::InvalidWindowConfig(_))
    ));

    // Zero-to-many secondary embedded window create / destroy / reopen cycles.
    let first = app
        .create_window(WindowConfig {
            title: "editor-first".to_string(),
            width: 320,
            height: 240,
            foreign_parent: Some(ForeignParent::X11(0xCAFE)),
            ..Default::default()
        })
        .expect("create first foreign-parented secondary window");
    assert_ne!(first, WindowId::PRIMARY);
    app.destroy_window(first)
        .expect("destroy first secondary window back to zero open editors");

    // Reopen two simultaneous embedded editors.
    let slot_a = app
        .create_window(WindowConfig {
            title: "editor-slot-a".to_string(),
            width: 400,
            height: 300,
            foreign_parent: Some(ForeignParent::X11(0xA001)),
            ..Default::default()
        })
        .expect("create slot_a");
    let slot_b = app
        .create_window(WindowConfig {
            title: "editor-slot-b".to_string(),
            width: 360,
            height: 260,
            foreign_parent: Some(ForeignParent::Win32(0xB002usize as *mut std::ffi::c_void)),
            ..Default::default()
        })
        .expect("create slot_b");

    // Combining foreign_parent and parent must fail.
    assert!(matches!(
        app.create_window(WindowConfig {
            title: "both-parents".to_string(),
            parent: Some(slot_a),
            foreign_parent: Some(ForeignParent::X11(0xDEAD)),
            ..Default::default()
        }),
        Err(PlatformError::InvalidWindowConfig(_))
    ));

    // Headless inspection records foreign_parent faithfully.
    let state_a = app
        .testing()
        .headless_window_state(slot_a)
        .expect("headless_window_state(slot_a)");
    assert_eq!(state_a.foreign_parent, Some(ForeignParent::X11(0xA001)));
    let state_b = app
        .testing()
        .headless_window_state(slot_b)
        .expect("headless_window_state(slot_b)");
    assert_eq!(
        state_b.foreign_parent,
        Some(ForeignParent::Win32(0xB002usize as *mut std::ffi::c_void))
    );

    // Programmatic resize updates window_metrics synchronously and emits WindowResized iff changed.
    assert!(matches!(
        app.set_window_size(slot_a, 0, 200),
        Err(PlatformError::InvalidArgument(_))
    ));
    assert!(matches!(
        app.set_window_size(slot_a, 200, 0),
        Err(PlatformError::InvalidArgument(_))
    ));

    // Drain initial events.
    let _ = app.poll_events().expect("initial poll_events");

    app.set_window_size(slot_a, 512, 384)
        .expect("set_window_size(slot_a, 512, 384)");
    let metrics_a = app
        .window_metrics(slot_a)
        .expect("window_metrics after set_window_size");
    assert_eq!(metrics_a.logical_size, (512, 384));
    assert_eq!(metrics_a.physical_size, (512, 384));

    let resize_events = app.poll_events().expect("poll_events after resize");
    assert!(
        resize_events.iter().any(|ev| matches!(
            ev,
            Event::WindowResized {
                window_id,
                physical_size: (512, 384),
                logical_size: (512, 384),
                ..
            } if *window_id == slot_a
        )),
        "expected WindowResized for slot_a, got: {resize_events:?}"
    );

    // Resizing to identical dimensions must NOT emit a duplicate WindowResized event.
    app.window(slot_a)
        .set_size(512, 384)
        .expect("Window::set_size with identical size");
    let no_resize_events = app.poll_events().expect("poll_events after no-op resize");
    assert!(
        !no_resize_events
            .iter()
            .any(|ev| matches!(ev, Event::WindowResized { window_id, .. } if *window_id == slot_a)),
        "no-op set_window_size must not emit WindowResized, got: {no_resize_events:?}"
    );

    // Breakout popup anchored to an embedded secondary window works cleanly.
    let popup_id = app
        .create_window(WindowConfig {
            title: "breakout-popup".to_string(),
            width: 180,
            height: 96,
            flags: WindowFlags::POPUP | WindowFlags::NO_FOCUS,
            parent: Some(slot_a),
            anchor: Some(Rect::new(24.0, 24.0, 120.0, 28.0)),
            ..Default::default()
        })
        .expect("create breakout popup anchored to embedded secondary window");
    app.destroy_window(popup_id)
        .expect("destroy breakout popup");

    // Accessibility tree works on secondary embedded windows when enabled.
    #[cfg(feature = "accessibility")]
    {
        let mut tree = app.accessibility_tree(slot_a);
        let root = tree.root().expect("slot_a accessibility root");
        tree.set_name(root, "Embedded Slot A").unwrap();
        tree.commit().expect("commit slot_a a11y tree");
    }

    // Abrupt foreign-parent destruction: emits WindowDestroyed, invalidates handle,
    // makes destroy_window idempotent once, and leaves sibling slot_b intact.
    app.testing()
        .simulate_foreign_parent_destroyed(slot_a)
        .expect("simulate_foreign_parent_destroyed(slot_a)");

    let destroy_events = app
        .poll_events()
        .expect("poll_events after simulated parent destruction");
    assert!(
        destroy_events.iter().any(|ev| matches!(
            ev,
            Event::WindowDestroyed { window_id } if *window_id == slot_a
        )),
        "expected Event::WindowDestroyed for slot_a, got: {destroy_events:?}"
    );

    assert_invalid_window(
        app.window_metrics(slot_a),
        slot_a,
        "window_metrics(destroyed slot_a)",
    );
    assert_invalid_window(
        app.set_window_size(slot_a, 300, 200),
        slot_a,
        "set_window_size(destroyed slot_a)",
    );
    assert_invalid_window(
        app.set_window_title(slot_a, "dead"),
        slot_a,
        "set_window_title(destroyed slot_a)",
    );
    assert!(
        app.destroy_window(slot_a).is_ok(),
        "first destroy_window after external destruction must succeed idempotently"
    );
    assert_invalid_window(
        app.destroy_window(slot_a),
        slot_a,
        "second destroy_window(destroyed slot_a)",
    );

    // Sibling slot_b remains fully live and resizable.
    app.set_window_size(slot_b, 420, 280)
        .expect("sibling slot_b still resizable after slot_a destroyed");
    assert_eq!(
        app.window_metrics(slot_b)
            .expect("slot_b metrics")
            .logical_size,
        (420, 280)
    );
    app.destroy_window(slot_b).expect("destroy slot_b");
}
