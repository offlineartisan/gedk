#![cfg(target_os = "linux")]

use gedk_platform::{
    AccessibilityMode, Backend, Event, PlatformApp, PlatformConfig, Rect, WindowConfig,
    WindowFlags, WindowId,
};

#[test]
fn wayland_popup_key_dispatch_stamps_popup_window_id() {
    if std::env::var("WAYLAND_DISPLAY")
        .unwrap_or_default()
        .is_empty()
    {
        eprintln!("skipping Wayland popup routing test: WAYLAND_DISPLAY is unset");
        return;
    }

    let mut app = PlatformApp::new(PlatformConfig {
        backend: Backend::Wayland,
        accessibility_mode: AccessibilityMode::Disabled,
        title: "Wayland Popup Routing Test".to_string(),
        width: 400,
        height: 300,
        resizable: true,
        ..Default::default()
    })
    .expect("Wayland PlatformApp init");

    assert_eq!(app.active_backend(), Backend::Wayland);

    // Open a focus-taking popup directly (no manual Wayland priming frame required).
    let popup_id = app
        .create_window(WindowConfig {
            title: "Focus Popup".to_string(),
            width: 200,
            height: 100,
            flags: WindowFlags::POPUP,
            parent: Some(WindowId::PRIMARY),
            anchor: Some(Rect::new(20.0, 20.0, 80.0, 24.0)),
            ..Default::default()
        })
        .expect("create focus-taking Wayland popup");
    assert_ne!(popup_id, WindowId::PRIMARY);

    // Drain any creation/focus events before dispatching our key.
    let _ = app.poll_events().expect("drain creation events");

    // Inject a key event tagged with PRIMARY (source surface) through Wayland's popup dispatch path.
    app.testing()
        .wayland_dispatch_key_to_popup(WindowId::PRIMARY, 65, 'a')
        .expect("dispatch key through Wayland popup routing");

    let events = app.poll_events().expect("poll routed events");
    let key_ev = events
        .iter()
        .find(|e| matches!(e, Event::Key { keycode: 65, .. }))
        .unwrap_or_else(|| panic!("expected routed Event::Key, got {events:?}"));
    let text_ev = events
        .iter()
        .find(|e| matches!(e, Event::TextInput { text, .. } if text == "a"))
        .unwrap_or_else(|| panic!("expected routed Event::TextInput, got {events:?}"));

    match key_ev {
        Event::Key { window_id, .. } => assert_eq!(
            *window_id, popup_id,
            "routed Event::Key must carry popup WindowId, not PRIMARY"
        ),
        _ => unreachable!(),
    }
    match text_ev {
        Event::TextInput { window_id, .. } => assert_eq!(
            *window_id, popup_id,
            "routed Event::TextInput must carry popup WindowId, not PRIMARY"
        ),
        _ => unreachable!(),
    }

    app.destroy_window(popup_id).expect("destroy popup");
}
