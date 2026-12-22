use std::time::{Duration, Instant};

use gedk_platform::testing::{NotoFont, find_noto_font};
use gedk_platform::{
    AccessibilityMode, AccessibilityPreferences, Backend, CursorShape, Modifiers, MouseMode,
    PlatformApp, PlatformConfig, PlatformEvent, TextDirection, WindowId,
};

#[test]
fn platform_features_and_bidi_carets_and_waker() {
    let mut app = PlatformApp::new(PlatformConfig {
        backend: Backend::Headless,
        accessibility_mode: AccessibilityMode::Disabled,
        app_id: Some("org.offlineartisan.feature_test".to_string()),
        title: "Feature Test".to_string(),
        width: 640,
        height: 480,
        ..Default::default()
    })
    .expect("create headless app");

    // #1 Configurable app_id propagated to ProjectSettings("application/config/name").
    assert_eq!(app.app_id(), "org.offlineartisan.feature_test");
    assert_eq!(
        app.testing().headless_project_app_id().unwrap(),
        "org.offlineartisan.feature_test"
    );

    // #4 Window and app icon from RGBA8 pixels.
    let rgba_4x4 = vec![255u8; 4 * 4 * 4];
    app.set_icon(4, 4, &rgba_4x4).expect("set_icon 4x4");
    app.set_window_icon(WindowId::PRIMARY, 4, 4, &rgba_4x4)
        .expect("set_window_icon 4x4");
    // Mismatched byte length must fail with InvalidArgument.
    assert!(app.set_icon(4, 4, &rgba_4x4[..16]).is_err());
    assert!(app.set_icon(0, 4, &[]).is_err());

    // #5 Custom cursor image and clear.
    let cursor_8x8 = vec![0x80u8; 8 * 8 * 4];
    app.set_custom_cursor_image(CursorShape::Arrow, 8, 8, &cursor_8x8, (2.0, 2.0))
        .expect("set_custom_cursor_image");
    // Hotspot outside cursor bounds must fail.
    assert!(
        app.set_custom_cursor_image(CursorShape::Arrow, 8, 8, &cursor_8x8, (12.0, 2.0))
            .is_err()
    );
    app.clear_custom_cursor_image(CursorShape::Arrow)
        .expect("clear_custom_cursor_image");

    // #6 Keep screen on.
    assert!(!app.is_screen_kept_on().unwrap());
    app.set_keep_screen_on(true).unwrap();
    assert!(app.is_screen_kept_on().unwrap());
    app.set_keep_screen_on(false).unwrap();
    assert!(!app.is_screen_kept_on().unwrap());

    // #7 Accessibility preferences (high contrast, reduce motion, reduce transparency).
    let default_prefs = app.accessibility_preferences().unwrap();
    assert_eq!(default_prefs, AccessibilityPreferences::default());
    let custom_prefs = AccessibilityPreferences {
        high_contrast: Some(true),
        reduce_motion: Some(true),
        reduce_transparency: Some(false),
    };
    app.testing()
        .headless_set_accessibility_preferences(custom_prefs)
        .unwrap();
    let read_prefs = app.accessibility_preferences().unwrap();
    assert_eq!(read_prefs, custom_prefs);
    assert!(read_prefs.prefers_high_contrast());
    assert!(read_prefs.prefers_reduced_motion());
    assert!(!read_prefs.prefers_reduced_transparency());

    // #8 Mouse mode, warp, and relative motion deltas on PointerMoved.
    assert_eq!(app.mouse_mode().unwrap(), MouseMode::Visible);
    for mode in [
        MouseMode::Hidden,
        MouseMode::Captured,
        MouseMode::Confined,
        MouseMode::ConfinedHidden,
        MouseMode::Visible,
    ] {
        app.set_mouse_mode(mode).unwrap();
        assert_eq!(app.mouse_mode().unwrap(), mode);
    }
    app.warp_mouse(WindowId::PRIMARY, 120.0, 80.0).unwrap();

    app.testing()
        .headless_inject_platform_event(&PlatformEvent::PointerMoved {
            window_id: WindowId::PRIMARY,
            x: 150.0,
            y: 90.0,
            delta_x: 12.5,
            delta_y: -7.25,
            modifiers: Modifiers::SHIFT,
        })
        .unwrap();
    let events = app.poll_platform_events().unwrap();
    assert!(events.iter().any(|ev| matches!(
        ev,
        PlatformEvent::PointerMoved {
            window_id: WindowId::PRIMARY,
            x,
            y,
            delta_x,
            delta_y,
            modifiers,
        } if (*x - 150.0).abs() < 1e-3
            && (*y - 90.0).abs() < 1e-3
            && (*delta_x - 12.5).abs() < 1e-3
            && (*delta_y - (-7.25)).abs() < 1e-3
            && *modifiers == Modifiers::SHIFT
    )));

    // #9 BiDi-aware carets, selection spans, hit-test, grapheme stepping, dominant direction.
    let mut text = app.text_engine();
    if let Ok(Some(latin_path)) = find_noto_font(NotoFont::Latin) {
        let font = text.load_font_file(latin_path).expect("load latin font");
        let mut shaped = text.create_shaped_text(TextDirection::Ltr).unwrap();
        shaped
            .add_string("Hello world", font, 20, None, None)
            .unwrap();
        shaped.shape().unwrap();

        assert_eq!(
            shaped.dominant_direction(0, 11).unwrap(),
            TextDirection::Ltr
        );
        assert_eq!(shaped.next_grapheme_pos(0).unwrap(), 1);
        assert_eq!(shaped.prev_grapheme_pos(5).unwrap(), 4);

        let c0 = shaped.carets(0).unwrap();
        let c5 = shaped.carets(5).unwrap();
        let c11 = shaped.carets(11).unwrap();
        assert!(
            c5.leading_caret.x > c0.leading_caret.x,
            "caret at index 5 ({}) should be right of index 0 ({})",
            c5.leading_caret.x,
            c0.leading_caret.x
        );
        assert!(
            c11.leading_caret.x > c5.leading_caret.x,
            "caret at end ({}) should be right of index 5 ({})",
            c11.leading_caret.x,
            c5.leading_caret.x
        );

        let spans = shaped.selection(0, 5).unwrap();
        assert_eq!(spans.len(), 1);
        assert!(spans[0].end > spans[0].start);

        let hit_start = shaped.hit_test_position(0.0).unwrap();
        let hit_mid = shaped.hit_test_position(c5.leading_caret.x).unwrap();
        let hit_end = shaped.hit_test_position(10_000.0).unwrap();
        assert_eq!(hit_start, 0);
        assert!((hit_mid - 5).abs() <= 1, "hit_mid={hit_mid}");
        assert_eq!(hit_end, 11);

        // Mixed LTR + RTL (Arabic) selection & carets.
        if let Ok(Some(arabic_path)) = find_noto_font(NotoFont::Arabic) {
            let ar_font = text.load_font_file(arabic_path).expect("load arabic font");
            let mut bidi = text.create_shaped_text(TextDirection::Ltr).unwrap();
            // "ab مرحبا cd" (11 UTF-32 codepoints)
            bidi.add_string("ab ", font, 20, Some("en"), None).unwrap();
            bidi.add_string("مرحبا", ar_font, 20, Some("ar"), None)
                .unwrap();
            bidi.add_string(" cd", font, 20, Some("en"), None).unwrap();
            bidi.shape().unwrap();

            assert_eq!(bidi.dominant_direction(3, 8).unwrap(), TextDirection::Rtl);
            let rtl_spans = bidi.selection(3, 8).unwrap();
            assert!(!rtl_spans.is_empty());
            // Selecting across the LTR->RTL boundary produces visual spans covering both runs.
            let cross_spans = bidi.selection(1, 6).unwrap();
            assert!(!cross_spans.is_empty());
            // Caret inside RTL run should report RTL direction on at least one caret half.
            let mid_rtl = bidi.carets(5).unwrap();
            assert!(
                mid_rtl.leading_direction == TextDirection::Rtl
                    || mid_rtl.trailing_direction == TextDirection::Rtl,
                "expected RTL direction inside Arabic run, got {mid_rtl:?}"
            );
        }
    }

    // #12 Blocking wait_events + cross-thread EventWaker::wake + post-drop safety.
    let waker = app.waker().expect("create waker");
    let t0 = Instant::now();
    app.wait_events(Some(Duration::from_millis(25))).unwrap();
    assert!(
        t0.elapsed() >= Duration::from_millis(15),
        "wait_events with 25 ms timeout should actually sleep when idle"
    );

    // Pre-latched wake must cause wait_events to return immediately (no lost wakeup).
    waker.wake();
    let t1 = Instant::now();
    app.wait_events(Some(Duration::from_secs(5))).unwrap();
    assert!(
        t1.elapsed() < Duration::from_millis(500),
        "latched wake must prevent blocking"
    );

    // Cross-thread wake while blocked in wait_events(None).
    let bg_waker = waker.clone();
    let handle = std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(20));
        bg_waker.wake();
    });
    let t2 = Instant::now();
    app.wait_events(None).unwrap();
    let elapsed = t2.elapsed();
    handle.join().unwrap();
    assert!(
        elapsed >= Duration::from_millis(10) && elapsed < Duration::from_secs(2),
        "cross-thread wake took unexpected duration: {elapsed:?}"
    );

    // Dropping PlatformApp before waker and calling wake() must be a safe no-op.
    drop(app);
    waker.wake();
}
