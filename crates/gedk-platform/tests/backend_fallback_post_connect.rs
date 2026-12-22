#![cfg(target_os = "linux")]

use gedk_platform::{AccessibilityMode, Backend, PlatformApp, PlatformConfig, WindowId};

#[test]
fn auto_backend_falls_back_to_x11_on_post_connect_wayland_failure() {
    if std::env::var("DISPLAY").unwrap_or_default().is_empty()
        || std::env::var("WAYLAND_DISPLAY")
            .unwrap_or_default()
            .is_empty()
    {
        eprintln!("skipping post-connect Wayland fallback test: WAYLAND_DISPLAY or DISPLAY unset");
        return;
    }

    unsafe {
        std::env::set_var("GEDK_FORCE_WAYLAND_POST_CONNECT_FAIL", "1");
    }

    let mut app = PlatformApp::new(PlatformConfig {
        backend: Backend::Auto,
        accessibility_mode: AccessibilityMode::Disabled,
        title: "Fallback Post-Connect Test".to_string(),
        width: 320,
        height: 240,
        resizable: true,
        ..Default::default()
    })
    .expect("Backend::Auto should unwind partial Wayland resources and fall back cleanly to X11");

    unsafe {
        std::env::remove_var("GEDK_FORCE_WAYLAND_POST_CONNECT_FAIL");
    }

    assert_eq!(app.active_backend(), Backend::X11);
    app.make_current(WindowId::PRIMARY)
        .expect("X11 EGL make_current after post-connect Wayland fallback");
    let _ = app.poll_events().expect("poll_events on X11");
}
