#![cfg(target_os = "linux")]

//! Live Wayland integration test exercising `WaylandThread::_wl_data_device_on_enter`,
//! `_wl_data_device_on_motion`, `DropFilesEventMessage`, and `DisplayServerWayland::process_events()`
//! 2-argument drop callback forwarding while the ordinary pointer position differs from the drop
//! coordinates.

use gedk_platform::{
    AccessibilityMode, Backend, PlatformApp, PlatformConfig, PlatformEvent, WindowId,
};

#[test]
fn wayland_native_dnd_enter_motion_drop_delivers_surface_local_coordinates() {
    if std::env::var("WAYLAND_DISPLAY")
        .unwrap_or_default()
        .is_empty()
    {
        eprintln!("skipping Wayland DnD drop position test: WAYLAND_DISPLAY is unset");
        return;
    }

    let mut app = PlatformApp::new(PlatformConfig {
        backend: Backend::Wayland,
        accessibility_mode: AccessibilityMode::Disabled,
        title: "Wayland DnD Drop Position Test".to_string(),
        width: 320,
        height: 240,
        resizable: false,
        ..Default::default()
    })
    .expect("Wayland PlatformApp init");

    assert_eq!(app.active_backend(), Backend::Wayland);

    // Enable extended events and drain startup events so drop_files_callback is attached.
    let _ = app
        .poll_platform_events()
        .expect("initial poll_platform_events");

    // 1. Ordinary pointer sits at (30, 30); DnD enters at (55, 65), moves to (131, 131), then drops.
    app.testing()
        .wayland_simulate_dnd_drop(
            WindowId::PRIMARY,
            (30.0, 30.0),
            (55.0, 65.0),
            Some((131.0, 131.0)),
            &["/tmp/dropped-motion.txt"],
        )
        .expect("simulate Wayland DnD enter+motion+drop");

    let events = app
        .poll_platform_events()
        .expect("poll FilesDropped after enter+motion+drop");
    let drop_ev = events
        .iter()
        .find_map(|ev| match ev {
            PlatformEvent::FilesDropped {
                window_id,
                paths,
                position,
            } => Some((*window_id, paths.clone(), *position)),
            _ => None,
        })
        .unwrap_or_else(|| panic!("expected PlatformEvent::FilesDropped, got {events:?}"));

    assert_eq!(drop_ev.0, WindowId::PRIMARY);
    assert_eq!(drop_ev.1, vec!["/tmp/dropped-motion.txt".to_string()]);
    let (dx, dy) = drop_ev
        .2
        .expect("Wayland FilesDropped must carry surface-local drop position");
    assert!(
        (dx - 131.0).abs() < 0.05 && (dy - 131.0).abs() < 0.05,
        "expected drop position (131, 131) rather than stale pointer (30, 30), got ({dx}, {dy})"
    );

    // 2. Ordinary pointer sits at (12, 18); DnD enters at (92.5, 44.25) and drops without motion.
    app.testing()
        .wayland_simulate_dnd_drop(
            WindowId::PRIMARY,
            (12.0, 18.0),
            (92.5, 44.25),
            None,
            &["/tmp/dropped-enter.txt"],
        )
        .expect("simulate Wayland DnD enter-only+drop");

    let events2 = app
        .poll_platform_events()
        .expect("poll FilesDropped after enter-only+drop");
    let drop_ev2 = events2
        .iter()
        .find_map(|ev| match ev {
            PlatformEvent::FilesDropped {
                window_id,
                paths,
                position,
            } => Some((*window_id, paths.clone(), *position)),
            _ => None,
        })
        .unwrap_or_else(|| panic!("expected second PlatformEvent::FilesDropped, got {events2:?}"));

    assert_eq!(drop_ev2.0, WindowId::PRIMARY);
    assert_eq!(drop_ev2.1, vec!["/tmp/dropped-enter.txt".to_string()]);
    let (dx2, dy2) = drop_ev2
        .2
        .expect("enter-only Wayland FilesDropped must carry enter position");
    assert!(
        (dx2 - 92.5).abs() < 0.05 && (dy2 - 44.25).abs() < 0.05,
        "expected enter position (92.5, 44.25) rather than stale pointer (12, 18), got ({dx2}, {dy2})"
    );
}
