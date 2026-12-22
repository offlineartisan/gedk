#![cfg(target_os = "linux")]

mod live;

use live::draw_and_read_back;
use gedk_platform::{
    AccessibilityMode, Backend, ForeignParent, PlatformApp, PlatformConfig, PlatformError,
    PrimaryWindowMode, Rect, WindowConfig, WindowId,
};
use gedk_renderer::Renderer2D;

#[test]
fn wayland_hidden_primary_and_rejects_foreign_parent() {
    if std::env::var_os("WAYLAND_DISPLAY").is_none_or(|v| v.is_empty()) {
        eprintln!("skipping wayland_rejects_foreign_parent: WAYLAND_DISPLAY is not set");
        return;
    }

    let mut app = PlatformApp::new(PlatformConfig {
        backend: Backend::Wayland,
        accessibility_mode: AccessibilityMode::Disabled,
        app_id: None,
        title: "Wayland Hidden Primary Test".to_string(),
        width: 320,
        height: 240,
        resizable: true,
        primary_window_mode: PrimaryWindowMode::Hidden,
        host_pumped: false,
    })
    .expect("PlatformApp::new(Backend::Wayland, PrimaryWindowMode::Hidden)");

    assert_eq!(app.active_backend(), Backend::Wayland);
    assert_eq!(app.primary_window_mode(), PrimaryWindowMode::Hidden);
    assert!(matches!(
        app.make_current(WindowId::PRIMARY),
        Err(PlatformError::InvalidWindow(0))
    ));

    // Wayland explicitly rejects ForeignParent::X11 (and Win32/AppKit) with InvalidWindowConfig.
    assert!(matches!(
        app.create_window(WindowConfig {
            title: "wayland-foreign-x11".to_string(),
            width: 240,
            height: 160,
            foreign_parent: Some(ForeignParent::X11(0x1234)),
            ..Default::default()
        }),
        Err(PlatformError::InvalidWindowConfig(_))
    ));

    // Normal secondary toplevel window still works under PrimaryWindowMode::Hidden on Wayland.
    let win = app
        .create_window(WindowConfig {
            title: "wayland-secondary-under-hidden-primary".to_string(),
            width: 300,
            height: 200,
            ..Default::default()
        })
        .expect("create secondary window on Wayland with hidden primary");

    let mut renderer = Renderer2D::new(&app).expect("Renderer2D::new on Wayland");
    draw_and_read_back(
        &mut renderer,
        &mut app,
        win,
        [0.10, 0.16, 0.24, 1.0],
        "wayland secondary",
        |frame| frame.draw_rect(Rect::new(16.0, 16.0, 120.0, 64.0), [0.9, 0.4, 0.2, 1.0]),
    )
    .expect("render secondary window on Wayland");

    app.destroy_window(win).expect("destroy secondary window");
    // Dropping Renderer2D with zero open editors in PrimaryWindowMode::Hidden must succeed cleanly.
    drop(renderer);
}
