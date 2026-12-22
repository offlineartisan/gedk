//! Headless integration test verifying Layer 1 GPUI Platform parity APIs:
//! - Legacy exhaustive `Event` enum backward compatibility (13 variants, no wildcard match)
//! - Opt-in `PlatformEvent` stream (`poll_platform_events`) with key unicode/location,
//!   enter/exit, precise scroll, magnify, touch, touch_drag, FilesDropped with coordinates,
//!   FileDialogResult + cancellation, and AppearanceChanged
//! - Clipboard, primary clipboard, cursor shapes, multi-monitor displays, window controls/chrome
//! - System font discovery, coverage-checked fallback, and normal `TextEngine::shape_text` fallback

use std::path::PathBuf;

use gedk_platform::testing::{NotoFont, find_noto_font};
use gedk_platform::{
    AccessibilityMode, Appearance, Backend, CursorShape, Event, FileDialogMode, FileDialogOptions,
    KeyLocation, Modifiers, POINTER_BUTTON_LEFT, PlatformApp, PlatformConfig, PlatformEvent, Rect,
    TextDirection, WindowConfig, WindowFlags, WindowId, WindowMode, WindowResizeEdge,
    key_name_to_keycode, keycode_to_key_name,
};

/// Compile-time proof that legacy `Event` retains its exact 13-variant exhaustive contract.
fn assert_legacy_event_exhaustive(ev: &Event) -> &'static str {
    match ev {
        Event::WindowCloseRequested { .. } => "close",
        Event::WindowDestroyed { .. } => "destroyed",
        Event::WindowResized { .. } => "resized",
        Event::WindowScaleChanged { .. } => "scaled",
        Event::WindowFocusChanged { .. } => "focus",
        Event::PointerMoved { .. } => "moved",
        Event::PointerButton { .. } => "button",
        Event::PointerScroll { .. } => "scroll",
        Event::Key { .. } => "key",
        Event::TextInput { .. } => "text",
        Event::ImePreedit { .. } => "preedit",
        Event::ImeCommit { .. } => "commit",
        Event::AccessibilityAction { .. } => "a11y",
    }
}

#[test]
fn platform_gpui_layer_apis_headless() {
    let mut app = PlatformApp::new(PlatformConfig {
        backend: Backend::Headless,
        accessibility_mode: AccessibilityMode::Disabled,
        title: "gpui-platform-test".to_string(),
        width: 800,
        height: 600,
        resizable: true,
        ..Default::default()
    })
    .expect("create headless app");

    // 0. Legacy poll_events still works without extended events.
    for ev in app.poll_events().unwrap() {
        let _ = assert_legacy_event_exhaustive(&ev);
    }

    // 1. Clipboard & primary selection round-trip
    assert!(!app.has_clipboard().unwrap());
    app.set_clipboard("Hello GPUI Clipboard!").unwrap();
    assert!(app.has_clipboard().unwrap());
    assert_eq!(app.clipboard().unwrap(), "Hello GPUI Clipboard!");
    app.set_primary_clipboard("Primary selection text").unwrap();
    assert_eq!(app.primary_clipboard().unwrap(), "Primary selection text");

    // 2. Cursor shapes
    assert_eq!(app.cursor_shape().unwrap(), CursorShape::Arrow);
    for shape in [
        CursorShape::IBeam,
        CursorShape::PointingHand,
        CursorShape::HSize,
        CursorShape::VSize,
        CursorShape::Move,
        CursorShape::Forbidden,
        CursorShape::Arrow,
    ] {
        app.set_cursor_shape(shape).unwrap();
        assert_eq!(app.cursor_shape().unwrap(), shape);
    }

    // 3. Multi-monitor display enumeration
    let displays = app.displays().unwrap();
    assert!(!displays.is_empty());
    let primary_id = app.primary_display().unwrap();
    assert!(displays.iter().any(|d| d.id == primary_id && d.is_primary));
    assert!(displays[0].bounds.width > 0.0 && displays[0].bounds.height > 0.0);
    assert!(displays[0].scale > 0.0);
    assert_eq!(
        app.window_current_display(WindowId::PRIMARY).unwrap(),
        primary_id
    );

    // 4. Window controls & chrome (position, min/max size, mode, borderless/decorations, focus, drag/resize)
    let win = app.primary_window();
    win.set_position(120, 80).unwrap();
    assert_eq!(win.position().unwrap(), (120, 80));
    win.set_min_size(320, 200).unwrap();
    assert_eq!(win.min_size().unwrap(), (320, 200));
    win.set_max_size(1600, 1200).unwrap();
    assert_eq!(win.max_size().unwrap(), (1600, 1200));
    assert_eq!(win.mode().unwrap(), WindowMode::Windowed);
    win.set_mode(WindowMode::Maximized).unwrap();
    assert_eq!(win.mode().unwrap(), WindowMode::Maximized);
    win.set_mode(WindowMode::Fullscreen).unwrap();
    assert_eq!(win.mode().unwrap(), WindowMode::Fullscreen);
    win.set_mode(WindowMode::Minimized).unwrap();
    assert_eq!(win.mode().unwrap(), WindowMode::Minimized);
    win.set_mode(WindowMode::Windowed).unwrap();

    assert!(win.is_decorated().unwrap());
    win.set_decorated(false).unwrap();
    assert!(!win.is_decorated().unwrap());
    assert!(win.flag(WindowFlags::BORDERLESS).unwrap());
    win.set_decorated(true).unwrap();
    assert!(win.is_decorated().unwrap());

    assert!(win.is_focused().unwrap());
    win.request_attention().unwrap();
    win.start_drag().unwrap();
    win.start_resize(WindowResizeEdge::BottomRight).unwrap();

    // Create secondary window and test activation switching focus.
    let sec_id = app
        .create_window(WindowConfig {
            title: "Secondary".to_string(),
            width: 400,
            height: 300,
            ..Default::default()
        })
        .unwrap();
    app.activate_window(sec_id).unwrap();
    assert!(app.is_window_focused(sec_id).unwrap());
    assert!(!app.is_window_focused(WindowId::PRIMARY).unwrap());
    app.activate_window(WindowId::PRIMARY).unwrap();
    assert!(app.is_window_focused(WindowId::PRIMARY).unwrap());
    app.destroy_window(sec_id).unwrap();

    // 5. Appearance + accent color + AppearanceChanged event on opt-in PlatformEvent stream
    let initial_app = app.appearance().unwrap();
    assert_eq!(initial_app, Appearance::Light);
    let accent = app.accent_color().unwrap();
    assert!(accent[3] > 0.0);
    app.testing()
        .headless_set_appearance(Appearance::Dark)
        .unwrap();
    assert_eq!(app.appearance().unwrap(), Appearance::Dark);
    let events = app.poll_platform_events().unwrap();
    assert!(events.contains(&PlatformEvent::AppearanceChanged {
        appearance: Appearance::Dark,
    }));

    // 6. open_url
    app.open_url("https://example.com/gedk").unwrap();
    assert_eq!(
        app.testing().headless_last_opened_url().unwrap(),
        "https://example.com/gedk"
    );

    // 7. Native file dialog round-trip & cancellation API
    app.testing()
        .headless_set_file_dialog_response(true, &["/tmp/a.rs", "/tmp/b.rs"])
        .unwrap();
    let req_id = app
        .show_file_dialog(
            WindowId::PRIMARY,
            &FileDialogOptions {
                title: "Open Sources".to_string(),
                mode: FileDialogMode::OpenFiles,
                filters: vec!["*.rs;Rust".to_string()],
                ..Default::default()
            },
        )
        .unwrap();
    let events = app.poll_platform_events().unwrap();
    assert!(events.contains(&PlatformEvent::FileDialogResult {
        window_id: WindowId::PRIMARY,
        request_id: req_id,
        confirmed: true,
        paths: vec![PathBuf::from("/tmp/a.rs"), PathBuf::from("/tmp/b.rs")],
    }));
    // Cancelling an already-completed or unknown request_id is a clean no-op.
    app.cancel_file_dialog(req_id).unwrap();

    // 8. Drag-and-drop FilesDropped event with explicit window-relative drop position
    app.testing()
        .headless_inject_drop_files_at(
            WindowId::PRIMARY,
            &["/tmp/dropped.png"],
            Some((145.0, 210.5)),
        )
        .unwrap();
    let events = app.poll_platform_events().unwrap();
    assert!(events.contains(&PlatformEvent::FilesDropped {
        window_id: WindowId::PRIMARY,
        paths: vec![PathBuf::from("/tmp/dropped.png")],
        position: Some((145.0, 210.5)),
    }));

    // 9. Rich input events (enter/exit, precise scroll, magnify, touch, touch_drag, key with unicode/location, IME)
    let injected = vec![
        PlatformEvent::PointerEntered {
            window_id: WindowId::PRIMARY,
        },
        PlatformEvent::PointerScrollPrecise {
            window_id: WindowId::PRIMARY,
            delta_x: -4.5,
            delta_y: 12.25,
            x: 100.0,
            y: 120.0,
            modifiers: Modifiers::CTRL,
        },
        PlatformEvent::MagnifyGesture {
            window_id: WindowId::PRIMARY,
            factor: 1.25,
            x: 200.0,
            y: 150.0,
            modifiers: Modifiers::empty(),
        },
        PlatformEvent::Touch {
            window_id: WindowId::PRIMARY,
            touch_id: 3,
            pressed: true,
            canceled: false,
            double_tap: true,
            x: 40.0,
            y: 60.0,
        },
        PlatformEvent::TouchDrag {
            window_id: WindowId::PRIMARY,
            touch_id: 3,
            x: 50.0,
            y: 75.0,
            delta_x: 10.0,
            delta_y: 15.0,
            pressure: 0.75,
        },
        PlatformEvent::Key {
            window_id: WindowId::PRIMARY,
            keycode: key_name_to_keycode("a").unwrap(),
            physical_keycode: 65,
            unicode: Some('A'),
            location: KeyLocation::Left,
            pressed: true,
            echo: false,
            modifiers: Modifiers::SHIFT,
        },
        PlatformEvent::PointerButton {
            window_id: WindowId::PRIMARY,
            button: POINTER_BUTTON_LEFT,
            pressed: true,
            x: 50.0,
            y: 75.0,
            modifiers: Modifiers::SHIFT,
        },
        PlatformEvent::ImePreedit {
            window_id: WindowId::PRIMARY,
            text: "nihon".to_string(),
            cursor_start: 0,
            cursor_end: 5,
        },
        PlatformEvent::ImeCommit {
            window_id: WindowId::PRIMARY,
            text: "日本".to_string(),
        },
        PlatformEvent::PointerExited {
            window_id: WindowId::PRIMARY,
        },
    ];
    for ev in &injected {
        app.testing().headless_inject_platform_event(ev).unwrap();
    }
    let polled = app.poll_platform_events().unwrap();
    assert_eq!(polled, injected);

    // 10. Keycode name mapping & IME rect
    let enter_code = key_name_to_keycode("enter").unwrap();
    assert_eq!(keycode_to_key_name(enter_code), "enter");
    assert_eq!(keycode_to_key_name('S' as u32), "s");
    app.set_ime_active(WindowId::PRIMARY, true).unwrap();
    app.set_ime_rect(WindowId::PRIMARY, Rect::new(24.0, 48.0, 2.0, 18.0))
        .unwrap();

    // 11. System font discovery, coverage-based fallback, and TextServerAdvanced shaping fallback
    let mut text = app.text_engine();
    let fonts = text.system_fonts().unwrap();
    #[cfg(target_os = "linux")]
    {
        assert!(
            !fonts.is_empty(),
            "expected Fontconfig to discover system fonts"
        );
        let path = text
            .system_font_path("sans-serif", 400, 100, false)
            .unwrap()
            .expect("expected sans-serif system font path");
        assert!(path.is_file(), "font path should exist: {path:?}");
        let fallback_paths = text
            .system_font_paths_for_text(
                "sans-serif",
                "Hello World 123",
                Some("en"),
                400,
                100,
                false,
            )
            .unwrap();
        assert!(
            !fallback_paths.is_empty(),
            "expected coverage-matched fallback paths for Latin text"
        );
    }

    // Exercise TextServerAdvanced automatic system font fallback with a base Latin face shaping
    // Japanese characters: verify non-zero fallback FontId, rasterization without caller ownership,
    // and rejection of caller free_font on TextServer-owned fallback handles.
    if let Ok(Some(latin_path)) = find_noto_font(NotoFont::Latin) {
        let latin_font = text.load_font_file(&latin_path).expect("load latin font");
        let cjk_paths = text
            .system_font_paths_for_text("Noto Sans", "日本語", Some("ja"), 400, 100, false)
            .unwrap();
        for p in &cjk_paths {
            assert!(p.is_file(), "fallback path should exist: {p:?}");
        }
        let shaped = text
            .shape_text(
                "日本語",
                latin_font,
                22,
                TextDirection::Ltr,
                Some("ja"),
                None,
            )
            .expect("shape CJK with automatic system fallback");
        let glyphs = shaped.glyphs().expect("glyphs");
        if !cjk_paths.is_empty() {
            assert!(
                !glyphs.is_empty(),
                "expected shaped glyphs for Japanese text when CJK fallback font exists"
            );
            let mut fallback_font = None;
            let mut rasterized_non_empty = 0usize;
            for g in &glyphs {
                assert_ne!(
                    g.font_id.raw(),
                    0,
                    "automatic system fallback must assign a valid FontId (not FontId(0))"
                );
                assert_ne!(
                    g.font_id, latin_font,
                    "Japanese glyph should resolve to a system fallback font rather than Latin-only face"
                );
                assert_ne!(g.glyph_index, 0, "expected non-.notdef glyph index");
                fallback_font = Some(g.font_id);
                let bmp = text
                    .rasterize_glyph(g.font_id, g.font_size as u32, g.glyph_index)
                    .expect("rasterize TextServer-owned fallback glyph");
                if let Some(bmp) = bmp
                    && bmp.width > 0
                    && bmp.height > 0
                    && bmp.pixels.iter().any(|&b| b > 0)
                {
                    rasterized_non_empty += 1;
                }
            }
            assert_eq!(
                rasterized_non_empty,
                glyphs.len(),
                "every Japanese fallback glyph should rasterize non-empty pixels"
            );
            let fb = fallback_font.expect("fallback font id");
            let free_err = text.free_font(fb);
            assert!(
                matches!(
                    free_err,
                    Err(gedk_platform::PlatformError::InvalidFont(_))
                ),
                "caller must not be allowed to free TextServer-owned fallback handle, got {free_err:?}"
            );
        }
    }
    let _ = fonts;
}
