#[cfg(not(target_os = "macos"))]
fn main() {}

#[cfg(target_os = "macos")]
mod live;

#[cfg(target_os = "macos")]
fn main() {
    use live::{draw_and_read_back, exercise_ime, live_metrics, open_and_close, open_window};
    use gedk_platform::testing::{NotoFont, load_noto_font_bytes};
    use gedk_platform::{
        AccessibilityMode, Backend, CursorShape, Event, PlatformApp, PlatformConfig, Rect,
        TextDirection, WindowConfig, WindowFlags, WindowId, WindowMode,
    };
    use gedk_renderer::Renderer2D;
    use std::ffi::{CString, c_char, c_void};
    use std::time::{Duration, Instant};

    #[repr(C)]
    #[derive(Copy, Clone, Debug)]
    struct NSRange {
        location: usize,
        length: usize,
    }
    #[repr(C)]
    #[derive(Copy, Clone, Debug)]
    struct NSPoint {
        x: f64,
        y: f64,
    }
    #[repr(C)]
    #[derive(Copy, Clone, Debug)]
    struct NSSize {
        width: f64,
        height: f64,
    }
    #[repr(C)]
    #[derive(Copy, Clone, Debug)]
    struct NSRect {
        origin: NSPoint,
        size: NSSize,
    }

    unsafe extern "C" {
        fn objc_getClass(name: *const c_char) -> *mut c_void;
        fn sel_registerName(name: *const c_char) -> *mut c_void;
        fn objc_msgSend();
    }

    unsafe fn sel(name: &str) -> *mut c_void {
        let cstr = CString::new(name).unwrap();
        unsafe { sel_registerName(cstr.as_ptr()) }
    }

    unsafe fn make_nsstring(s: &str) -> *mut c_void {
        let cls = unsafe { objc_getClass(c"NSString".as_ptr()) };
        let cstr = CString::new(s).unwrap();
        let f: unsafe extern "C" fn(*mut c_void, *mut c_void, *const c_char) -> *mut c_void =
            unsafe { std::mem::transmute(objc_msgSend as *const ()) };
        unsafe { f(cls, sel("stringWithUTF8String:"), cstr.as_ptr()) }
    }

    unsafe fn primary_content_view() -> *mut c_void {
        let msg_id: unsafe extern "C" fn(*mut c_void, *mut c_void) -> *mut c_void =
            unsafe { std::mem::transmute(objc_msgSend as *const ()) };
        let msg_usize: unsafe extern "C" fn(*mut c_void, *mut c_void) -> usize =
            unsafe { std::mem::transmute(objc_msgSend as *const ()) };
        let msg_idx: unsafe extern "C" fn(*mut c_void, *mut c_void, usize) -> *mut c_void =
            unsafe { std::mem::transmute(objc_msgSend as *const ()) };
        let responds: unsafe extern "C" fn(*mut c_void, *mut c_void, *mut c_void) -> i8 =
            unsafe { std::mem::transmute(objc_msgSend as *const ()) };
        unsafe {
            let nsapp = msg_id(
                objc_getClass(c"NSApplication".as_ptr()),
                sel("sharedApplication"),
            );
            let windows = msg_id(nsapp, sel("windows"));
            let count = msg_usize(windows, sel("count"));
            for i in 0..count {
                let win = msg_idx(windows, sel("objectAtIndex:"), i);
                let view = msg_id(win, sel("contentView"));
                if !view.is_null()
                    && responds(
                        view,
                        sel("respondsToSelector:"),
                        sel("setMarkedText:selectedRange:replacementRange:"),
                    ) != 0
                {
                    return view;
                }
            }
            std::ptr::null_mut()
        }
    }

    macos_live_window_popup_gl33_vsync_ime_and_teardown();

    fn macos_live_window_popup_gl33_vsync_ime_and_teardown() {
        let mut app = PlatformApp::new(PlatformConfig {
            backend: Backend::Auto,
            accessibility_mode: AccessibilityMode::Disabled,
            title: "macOS Live Window & Popup".to_string(),
            width: 480,
            height: 360,
            resizable: true,
            ..Default::default()
        })
        .expect("macOS PlatformApp::new(Backend::Auto) must succeed");

        assert_eq!(app.active_backend(), Backend::MacOS);

        let scale = live_metrics(&app, WindowId::PRIMARY, "primary").scale_factor;
        assert!(
            scale >= 1.0,
            "expected positive backingScaleFactor, got {scale}"
        );

        // VSync is manager-wide on macOS: a window made after the change inherits it.
        assert!(app.vsync(WindowId::PRIMARY).expect("initial vsync"));
        app.set_vsync(WindowId::PRIMARY, false)
            .expect("disable vsync");
        assert!(!app.vsync(WindowId::PRIMARY).expect("vsync after disable"));

        let secondary_id = open_window(
            &mut app,
            "secondary top-level",
            WindowConfig {
                title: "macOS Secondary Top-Level".to_string(),
                width: 320,
                height: 220,
                flags: WindowFlags::RESIZABLE,
                parent: None,
                anchor: None,
                ..Default::default()
            },
        );
        assert!(
            !app.vsync(secondary_id).expect("secondary vsync"),
            "newly created macOS secondary top-level window must inherit manager-wide vsync=false"
        );
        app.destroy_window(secondary_id)
            .expect("destroy secondary top-level window on macOS");

        open_and_close(
            &mut app,
            "focusable popup",
            WindowConfig {
                title: "macOS Focusable Popup".to_string(),
                width: 200,
                height: 100,
                flags: WindowFlags::POPUP,
                parent: Some(WindowId::PRIMARY),
                anchor: Some(Rect::new(16.0, 24.0, 80.0, 24.0)),
                ..Default::default()
            },
        );

        let popup_id = open_window(
            &mut app,
            "breakout popup",
            WindowConfig {
                title: "macOS Breakout Popup".to_string(),
                width: 220,
                height: 120,
                flags: WindowFlags::POPUP | WindowFlags::NO_FOCUS,
                parent: Some(WindowId::PRIMARY),
                anchor: Some(Rect::new(32.0, 48.0, 96.0, 28.0)),
                ..Default::default()
            },
        );
        assert!(
            !app.vsync(popup_id).expect("popup vsync"),
            "newly created macOS popup must inherit manager-wide vsync=false"
        );

        app.set_vsync(WindowId::PRIMARY, true)
            .expect("re-enable vsync");
        assert!(app.vsync(WindowId::PRIMARY).expect("primary vsync true"));
        assert!(app.vsync(popup_id).expect("popup vsync true"));

        // Exercise Cocoa NSTextInputClient IME activation & caret rect APIs, plus an in-process
        // NSTextInputClient round-trip verifying UTF-16->scalar cursor conversion, caret screen
        // rect reporting, and preedit->commit ordering.
        exercise_ime(&mut app);
        app.set_ime_active(WindowId::PRIMARY, true)
            .expect("enable IME for NSTextInputClient round-trip");
        app.set_ime_rect(WindowId::PRIMARY, Rect::new(40.0, 60.0, 4.0, 22.0))
            .expect("set IME rect for NSTextInputClient round-trip");
        let _ = app.poll_events().expect("drain before IME round-trip");
        unsafe {
            let view = primary_content_view();
            assert!(
                !view.is_null(),
                "expected live NSTextInputClient contentView"
            );
            let preedit_ns = make_nsstring("a😀b");
            let set_marked: unsafe extern "C" fn(
                *mut c_void,
                *mut c_void,
                *mut c_void,
                NSRange,
                NSRange,
            ) = std::mem::transmute(objc_msgSend as *const ());
            set_marked(
                view,
                sel("setMarkedText:selectedRange:replacementRange:"),
                preedit_ns,
                NSRange {
                    location: 1,
                    length: 2,
                },
                NSRange {
                    location: usize::MAX,
                    length: 0,
                },
            );

            let first_rect_fn: unsafe extern "C" fn(
                *mut c_void,
                *mut c_void,
                NSRange,
                *mut NSRange,
            ) -> NSRect = std::mem::transmute(objc_msgSend as *const ());
            let caret_screen_rect = first_rect_fn(
                view,
                sel("firstRectForCharacterRange:actualRange:"),
                NSRange {
                    location: 0,
                    length: 0,
                },
                std::ptr::null_mut(),
            );
            assert!(
                caret_screen_rect.size.width >= 1.0 && caret_screen_rect.size.height >= 1.0,
                "expected positive Cocoa IME caret rect, got {caret_screen_rect:?}"
            );

            let commit_ns = make_nsstring("日本語");
            let insert_text: unsafe extern "C" fn(*mut c_void, *mut c_void, *mut c_void, NSRange) =
                std::mem::transmute(objc_msgSend as *const ());
            insert_text(
                view,
                sel("insertText:replacementRange:"),
                commit_ns,
                NSRange {
                    location: usize::MAX,
                    length: 0,
                },
            );
        }
        let ime_events = app.poll_events().expect("poll_events after IME round-trip");
        assert!(
            ime_events.iter().any(|ev| matches!(
                ev,
                Event::ImePreedit {
                    text,
                    cursor_start: 1,
                    cursor_end: 2,
                    ..
                } if text == "a😀b"
            )),
            "expected ImePreedit(\"a😀b\", 1..2), got {ime_events:?}"
        );
        assert!(
            ime_events.iter().any(|ev| matches!(
                ev,
                Event::ImeCommit { text, .. } if text == "日本語"
            )),
            "expected ImeCommit(\"日本語\"), got {ime_events:?}"
        );
        app.set_ime_active(WindowId::PRIMARY, false)
            .expect("disable IME after NSTextInputClient round-trip");

        // Exercise macOS desktop, window management, cursor/icon, power assertion, and waker APIs.
        let displays = app.displays().expect("displays on macOS");
        assert!(!displays.is_empty(), "expected at least one macOS display");
        assert!(displays.iter().any(|d| d.is_primary));
        for d in &displays {
            assert!(d.bounds.width > 0.0 && d.bounds.height > 0.0);
            assert!(d.scale >= 1.0 && d.dpi > 0 && d.refresh_rate > 0.0);
        }
        let cur_disp = app
            .window_current_display(WindowId::PRIMARY)
            .expect("window_current_display");
        assert!(displays.iter().any(|d| d.id == cur_disp));

        let _appearance = app.appearance();
        let accent = app.accent_color().expect("accent_color on macOS");
        assert!(
            accent
                .iter()
                .all(|c| c.is_finite() && (0.0..=1.0).contains(c))
        );
        let prefs = app
            .accessibility_preferences()
            .expect("accessibility_preferences on macOS");
        assert!(prefs.high_contrast.is_some());
        assert!(prefs.reduce_motion.is_some());
        assert!(prefs.reduce_transparency.is_some());

        app.set_window_title(WindowId::PRIMARY, "macOS Renamed Title")
            .expect("set_window_title");
        app.set_window_min_size(WindowId::PRIMARY, 200, 150)
            .expect("set_window_min_size");
        assert_eq!(
            app.window_min_size(WindowId::PRIMARY).expect("min_size"),
            (200, 150)
        );
        app.set_window_max_size(WindowId::PRIMARY, 1200, 900)
            .expect("set_window_max_size");
        assert_eq!(
            app.window_max_size(WindowId::PRIMARY).expect("max_size"),
            (1200, 900)
        );
        let _pos = app
            .window_position(WindowId::PRIMARY)
            .expect("window_position");
        app.set_window_position(WindowId::PRIMARY, 120, 120)
            .expect("set_window_position");
        assert_eq!(
            app.window_mode(WindowId::PRIMARY).expect("window_mode"),
            WindowMode::Windowed
        );
        app.set_window_flag(WindowId::PRIMARY, WindowFlags::ALWAYS_ON_TOP, true)
            .expect("set ALWAYS_ON_TOP true");
        assert!(
            app.window_flag(WindowId::PRIMARY, WindowFlags::ALWAYS_ON_TOP)
                .expect("get ALWAYS_ON_TOP")
        );
        app.set_window_flag(WindowId::PRIMARY, WindowFlags::ALWAYS_ON_TOP, false)
            .expect("set ALWAYS_ON_TOP false");

        app.set_cursor_shape(CursorShape::IBeam)
            .expect("set_cursor_shape IBeam");
        assert_eq!(
            app.cursor_shape().expect("cursor_shape"),
            CursorShape::IBeam
        );
        let icon_px = vec![255u8; 16 * 16 * 4];
        app.set_custom_cursor_image(CursorShape::Cross, 16, 16, &icon_px, (4.0, 4.0))
            .expect("set_custom_cursor_image");
        app.clear_custom_cursor_image(CursorShape::Cross)
            .expect("clear_custom_cursor_image");
        app.set_cursor_shape(CursorShape::Arrow)
            .expect("restore Arrow cursor");
        app.set_window_icon(WindowId::PRIMARY, 16, 16, &icon_px)
            .expect("set_window_icon");

        app.set_keep_screen_on(true)
            .expect("set_keep_screen_on(true)");
        assert!(app.is_screen_kept_on().expect("is_screen_kept_on true"));
        app.set_keep_screen_on(false)
            .expect("set_keep_screen_on(false)");
        assert!(!app.is_screen_kept_on().expect("is_screen_kept_on false"));

        app.set_platform_events_enabled(true)
            .expect("set_platform_events_enabled");
        let _ = app.poll_events().expect("drain before wait_events");
        let waker = app.waker().expect("waker");
        let bg = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(30));
            waker.wake();
        });
        let start = Instant::now();
        app.wait_events(Some(Duration::from_secs(3)))
            .expect("wait_events woken by background waker");
        bg.join().expect("waker thread join");
        assert!(
            start.elapsed() < Duration::from_secs(2),
            "EventWaker must wake wait_events promptly on macOS (took {:?})",
            start.elapsed()
        );

        // Shaped text goes to both windows through the shared NSOpenGLContext.
        let mut text_engine = app.text_engine();
        let latin_bytes =
            load_noto_font_bytes(NotoFont::Latin).expect("load Latin system font on macOS");
        let font = text_engine
            .load_font_bytes(&latin_bytes)
            .expect("load font into TextServerAdvanced");
        let shaped = text_engine
            .shape_text(
                "macOS GL 3.3 Core",
                font,
                20,
                TextDirection::Ltr,
                Some("en"),
                None,
            )
            .expect("shape text");

        let mut renderer = Renderer2D::new(&app).expect("Renderer2D::new on macOS GL 3.3 Core");
        draw_and_read_back(
            &mut renderer,
            &mut app,
            WindowId::PRIMARY,
            [0.10, 0.14, 0.22, 1.0],
            "primary",
            |frame| {
                frame.draw_rect(Rect::new(24.0, 24.0, 200.0, 80.0), [0.85, 0.25, 0.20, 1.0]);
                frame.draw_rect_outline(
                    Rect::new(20.0, 20.0, 208.0, 88.0),
                    2.0,
                    [1.0, 1.0, 1.0, 1.0],
                );
                frame
                    .draw_shaped_text(&shaped, 32.0, 72.0, [1.0, 1.0, 1.0, 1.0])
                    .expect("draw shaped text on primary");
            },
        )
        .expect("begin primary frame on macOS GL 3.3 Core");
        draw_and_read_back(
            &mut renderer,
            &mut app,
            popup_id,
            [0.18, 0.12, 0.24, 1.0],
            "popup",
            |frame| {
                frame.draw_rect(Rect::new(12.0, 12.0, 140.0, 60.0), [0.20, 0.80, 0.45, 1.0]);
                frame
                    .draw_shaped_text(&shaped, 16.0, 48.0, [1.0, 1.0, 1.0, 1.0])
                    .expect("draw shaped text on popup");
            },
        )
        .expect("begin popup frame on macOS GL 3.3 Core");

        // Pump the Cocoa event queue and tear down in order.
        let _events = app.poll_events().expect("poll_events on macOS");
        drop(renderer);
        app.destroy_window(popup_id)
            .expect("destroy macOS popup window");
        let _events = app.poll_events().expect("poll_events after popup destroy");
    }
}
