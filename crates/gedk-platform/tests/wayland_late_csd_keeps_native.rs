#![cfg(target_os = "linux")]

use gedk_platform::{
    AccessibilityMode, Backend, PlatformApp, PlatformConfig, Rect, WindowConfig, WindowFlags,
    WindowId,
};

#[test]
fn wayland_late_csd_configure_keeps_native_toplevel_and_okit_app_in_sync() {
    if std::env::var("WAYLAND_DISPLAY")
        .unwrap_or_default()
        .is_empty()
    {
        eprintln!("skipping Wayland late CSD test: WAYLAND_DISPLAY is unset");
        return;
    }

    let mut app = PlatformApp::new(PlatformConfig {
        backend: Backend::Wayland,
        accessibility_mode: AccessibilityMode::Disabled,
        title: "Wayland Late CSD Keeps Native".to_string(),
        width: 400,
        height: 300,
        resizable: true,
        ..Default::default()
    })
    .expect("Wayland PlatformApp init");

    assert_eq!(app.active_backend(), Backend::Wayland);

    let before = app
        .testing()
        .wayland_decoration_state(WindowId::PRIMARY, false)
        .expect("inspect initial Wayland decoration state");
    assert!(before.ever_ready, "primary window must be ever_ready");
    assert!(before.ready, "primary window must be ready");
    assert!(
        !before.pending_libdecor_fallback,
        "mapped primary window must not have pending fallback"
    );

    if !before.has_xdg_toplevel {
        eprintln!(
            "compositor selected CSD on initial configure (state={before:?}); skipping SSD late-configure assertion"
        );
        return;
    }

    assert!(
        !before.has_libdecor_frame && !before.libdecor_context_loaded,
        "SSD window must keep libdecor lazy/unloaded before late configure: {before:?}"
    );

    // Attach a live child popup to prove late CLIENT_SIDE configure does not tear down popups.
    let popup_id = app
        .create_window(WindowConfig {
            title: "Live Popup".to_string(),
            width: 180,
            height: 90,
            flags: WindowFlags::POPUP | WindowFlags::NO_FOCUS,
            parent: Some(WindowId::PRIMARY),
            anchor: Some(Rect::new(20.0, 20.0, 80.0, 24.0)),
            ..Default::default()
        })
        .expect("create live popup before simulated late CSD configure");

    app.make_current(WindowId::PRIMARY)
        .expect("make_current primary before late CSD");
    app.swap_buffers(WindowId::PRIMARY)
        .expect("swap_buffers primary before late CSD");

    // Simulate a late mid-session CLIENT_SIDE decoration configure after mapping.
    // This triggers the explicit diagnostic WARN_PRINT and must keep the native xdg_toplevel intact.
    let after_inject = app
        .testing()
        .wayland_decoration_state(WindowId::PRIMARY, true)
        .expect("simulate late CLIENT_SIDE decoration configure");
    assert_eq!(
        after_inject, before,
        "late mid-session CLIENT_SIDE configure must leave native toplevel state unchanged"
    );

    // Pump events and verify both primary and popup remain alive and OkitApp remains in sync.
    let _ = app
        .poll_events()
        .expect("poll_events after late CSD configure");

    let after_poll = app
        .testing()
        .wayland_decoration_state(WindowId::PRIMARY, false)
        .expect("inspect state after poll_events");
    assert_eq!(
        after_poll, before,
        "poll_events must not trigger any runtime libdecor re-role or surface teardown"
    );

    let (w, h) = app
        .physical_size(WindowId::PRIMARY)
        .expect("primary physical size stays valid");
    assert!(w > 0 && h > 0);
    app.make_current(WindowId::PRIMARY)
        .expect("primary EGL context/surface stays valid");
    app.swap_buffers(WindowId::PRIMARY)
        .expect("primary swap_buffers stays valid");

    let (pw, ph) = app
        .physical_size(popup_id)
        .expect("popup physical size stays valid");
    assert!(pw > 0 && ph > 0);
    app.make_current(popup_id)
        .expect("popup EGL context/surface stays valid");
    app.swap_buffers(popup_id)
        .expect("popup swap_buffers stays valid");

    app.destroy_window(popup_id)
        .expect("OkitApp destroys popup cleanly in sync with DisplayServerWayland");
}
