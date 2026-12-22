#![cfg(target_os = "linux")]

use gedk_platform::{
    AccessibilityMode, Backend, PlatformApp, PlatformConfig, Rect, WindowConfig, WindowFlags,
    WindowId,
};

#[test]
fn wayland_direct_popup_succeeds_without_manual_initial_swap() {
    if std::env::var("WAYLAND_DISPLAY")
        .unwrap_or_default()
        .is_empty()
    {
        eprintln!("skipping Wayland direct popup test: WAYLAND_DISPLAY is unset");
        return;
    }

    let mut app = PlatformApp::new(PlatformConfig {
        backend: Backend::Wayland,
        accessibility_mode: AccessibilityMode::Disabled,
        title: "Wayland Direct Popup".to_string(),
        width: 400,
        height: 300,
        resizable: true,
        ..Default::default()
    })
    .expect("Wayland PlatformApp init");

    assert_eq!(app.active_backend(), Backend::Wayland);

    // Immediately create an anchored Popup | NoFocus window with NO manual swap_buffers()
    // and NO poll_events() in between.
    let popup_id = app
        .create_window(WindowConfig {
            title: "Direct Popup".to_string(),
            width: 200,
            height: 100,
            flags: WindowFlags::POPUP | WindowFlags::NO_FOCUS,
            parent: Some(WindowId::PRIMARY),
            anchor: Some(Rect::new(24.0, 24.0, 80.0, 24.0)),
            ..Default::default()
        })
        .expect("immediate create_window(Popup | NoFocus) after PlatformApp::new must succeed");

    assert_ne!(popup_id, WindowId::PRIMARY);
    let (pw, ph) = app.physical_size(popup_id).expect("popup physical size");
    assert!(pw > 0 && ph > 0);

    app.destroy_window(popup_id).expect("destroy direct popup");
}
