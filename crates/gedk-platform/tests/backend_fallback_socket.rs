#![cfg(target_os = "linux")]

use gedk_platform::{AccessibilityMode, Backend, PlatformApp, PlatformConfig, WindowId};

#[test]
fn auto_backend_falls_back_to_x11_on_invalid_wayland_socket() {
    if std::env::var("DISPLAY").unwrap_or_default().is_empty() {
        eprintln!("skipping X11 fallback test: DISPLAY is unset");
        return;
    }

    unsafe {
        std::env::set_var("WAYLAND_DISPLAY", "nonexistent-wayland-socket-for-test");
        std::env::remove_var("GEDK_FORCE_WAYLAND_POST_CONNECT_FAIL");
    }

    let mut app = PlatformApp::new(PlatformConfig {
        backend: Backend::Auto,
        accessibility_mode: AccessibilityMode::Disabled,
        title: "Fallback Socket Test".to_string(),
        width: 320,
        height: 240,
        resizable: true,
        ..Default::default()
    })
    .expect("Backend::Auto should cleanly fall back to X11 when WAYLAND_DISPLAY socket is missing");

    assert_eq!(app.active_backend(), Backend::X11);
    app.make_current(WindowId::PRIMARY)
        .expect("X11 EGL make_current after fallback");
    let _ = app.poll_events().expect("poll_events on X11");
}
