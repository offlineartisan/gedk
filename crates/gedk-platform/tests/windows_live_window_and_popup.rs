#![cfg(target_os = "windows")]

mod live;

use live::{draw_and_read_back, exercise_ime, live_metrics, open_and_close, open_window};
use gedk_platform::{
    AccessibilityMode, Backend, Event, PlatformApp, PlatformConfig, PlatformError, Rect,
    WindowConfig, WindowFlags, WindowId,
};
use gedk_renderer::Renderer2D;
use windows::Win32::Foundation::HWND;
use windows::Win32::UI::WindowsAndMessaging::{FindWindowW, GetForegroundWindow};
use windows::core::PCWSTR;

fn to_wide_null(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

fn find_engine_window(title: &str) -> Option<HWND> {
    let title_w = to_wide_null(title);
    unsafe { FindWindowW(PCWSTR::null(), PCWSTR(title_w.as_ptr())).ok() }
        .filter(|h| !h.is_invalid())
}

#[test]
fn windows_live_window_popup_gl_vsync_and_ime() {
    let pid = std::process::id();
    let primary_title = format!("gedk-platform-win-live-primary-{pid}");
    let popup_title = format!("gedk-platform-win-live-popup-{pid}");

    let mut app = PlatformApp::new(PlatformConfig {
        backend: Backend::Auto,
        accessibility_mode: AccessibilityMode::Auto,
        title: primary_title.clone(),
        width: 480,
        height: 360,
        resizable: true,
        ..Default::default()
    })
    .expect("PlatformApp::new(Backend::Auto) on Windows");

    assert_eq!(app.active_backend(), Backend::Windows);
    assert_eq!(
        app.testing().seam_implementations().display.1,
        gedk_platform::testing::Implementation::Rust
    );

    live_metrics(&app, WindowId::PRIMARY, "primary");

    let primary_hwnd = find_engine_window(&primary_title)
        .expect("FindWindowW must locate the native Win32 primary HWND");

    // Pump initial Win32 messages so focus state settles.
    let _ = app.poll_events().expect("initial poll_events");
    let fg_before_popup = unsafe { GetForegroundWindow() };

    // A POPUP | NO_FOCUS window must not steal focus.
    let popup_id = open_window(
        &mut app,
        "breakout popup",
        WindowConfig {
            title: popup_title.clone(),
            width: 220,
            height: 120,
            flags: WindowFlags::POPUP | WindowFlags::NO_FOCUS,
            parent: Some(WindowId::PRIMARY),
            anchor: Some(Rect::new(24.0, 24.0, 120.0, 28.0)),
            ..Default::default()
        },
    );

    let events = app.poll_events().expect("poll_events after popup");
    let popup_hwnd = find_engine_window(&popup_title);
    let fg_after_popup = unsafe { GetForegroundWindow() };
    if let Some(p_hwnd) = popup_hwnd {
        assert_ne!(
            fg_after_popup, p_hwnd,
            "POPUP | NO_FOCUS window must never steal foreground focus"
        );
    }
    if fg_before_popup == primary_hwnd {
        assert_eq!(
            fg_after_popup, primary_hwnd,
            "primary window must retain foreground focus when POPUP | NO_FOCUS opens"
        );
    }
    assert!(
        !events.iter().any(|ev| matches!(
            ev,
            Event::WindowFocusChanged {
                window_id,
                focused: false
            } if *window_id == WindowId::PRIMARY
        )),
        "POPUP | NO_FOCUS must not emit focus-out on primary window"
    );

    open_and_close(
        &mut app,
        "secondary top-level",
        WindowConfig {
            title: format!("gedk-platform-win-live-secondary-{pid}"),
            width: 320,
            height: 220,
            flags: WindowFlags::RESIZABLE,
            parent: None,
            anchor: None,
            ..Default::default()
        },
    );

    open_and_close(
        &mut app,
        "focusable popup",
        WindowConfig {
            title: format!("gedk-platform-win-live-focus-popup-{pid}"),
            width: 200,
            height: 100,
            flags: WindowFlags::POPUP,
            parent: Some(WindowId::PRIMARY),
            anchor: Some(Rect::new(16.0, 24.0, 80.0, 24.0)),
            ..Default::default()
        },
    );

    // Per-window VSync policy round-trip.
    assert!(app.vsync(WindowId::PRIMARY).expect("initial primary vsync"));
    app.set_vsync(WindowId::PRIMARY, false)
        .expect("disable primary vsync");
    assert!(!app.vsync(WindowId::PRIMARY).expect("primary vsync false"));
    assert!(
        app.vsync(popup_id)
            .expect("popup vsync independent of primary")
    );
    app.set_vsync(WindowId::PRIMARY, true)
        .expect("re-enable primary vsync");
    assert!(app.vsync(WindowId::PRIMARY).expect("primary vsync true"));

    // Per-window IMM32 IME activation and caret rectangle reporting.
    exercise_ime(&mut app);

    // Shared WGL OpenGL 3.3 Core rendering to both windows.
    // Fail loudly in CI or whenever GEDK_WINDOWS_MESA_DIR is configured.
    let require_gl33 = std::env::var_os("GEDK_WINDOWS_MESA_DIR")
        .is_some_and(|v| !v.is_empty())
        || std::env::var_os("CI").is_some_and(|v| !v.is_empty());
    let mut renderer =
        Renderer2D::new(&app).expect("Renderer2D GL 3.3 Core initialization on Windows");
    let primary = draw_and_read_back(
        &mut renderer,
        &mut app,
        WindowId::PRIMARY,
        [0.1, 0.2, 0.3, 1.0],
        "primary",
        |frame| frame.draw_rect(Rect::new(20.0, 20.0, 120.0, 80.0), [0.9, 0.3, 0.2, 1.0]),
    );
    match primary {
        Ok(()) => {
            draw_and_read_back(
                &mut renderer,
                &mut app,
                popup_id,
                [0.2, 0.4, 0.2, 1.0],
                "popup",
                |frame| frame.draw_rect(Rect::new(12.0, 12.0, 100.0, 60.0), [0.9, 0.7, 0.2, 1.0]),
            )
            .expect("begin frame on popup window");

            // Exercise shared VAO reuse across interleaved multi-window frames and ensure
            // destroying a secondary window while Renderer2D is live leaves GL state clean.
            let transient_win = open_window(
                &mut app,
                "transient gl window",
                WindowConfig {
                    title: format!("gedk-platform-win-live-transient-gl-{pid}"),
                    width: 240,
                    height: 160,
                    flags: WindowFlags::RESIZABLE,
                    parent: None,
                    anchor: None,
                    ..Default::default()
                },
            );
            draw_and_read_back(
                &mut renderer,
                &mut app,
                transient_win,
                [0.3, 0.2, 0.4, 1.0],
                "transient",
                |frame| frame.draw_rect(Rect::new(10.0, 10.0, 80.0, 60.0), [0.2, 0.8, 0.9, 1.0]),
            )
            .expect("render to transient secondary window");
            app.destroy_window(transient_win)
                .expect("destroy transient window while Renderer2D is alive");

            // Second frames on primary and popup reuse the shared VAO cleanly after destroy.
            draw_and_read_back(
                &mut renderer,
                &mut app,
                WindowId::PRIMARY,
                [0.15, 0.25, 0.35, 1.0],
                "primary-second",
                |frame| frame.draw_rect(Rect::new(30.0, 30.0, 100.0, 70.0), [0.8, 0.5, 0.2, 1.0]),
            )
            .expect("second frame on primary window");
            draw_and_read_back(
                &mut renderer,
                &mut app,
                popup_id,
                [0.25, 0.35, 0.25, 1.0],
                "popup-second",
                |frame| frame.draw_rect(Rect::new(16.0, 16.0, 90.0, 50.0), [0.7, 0.8, 0.2, 1.0]),
            )
            .expect("second frame on popup window");

            let gl_get_error_ptr = app.gl_proc_address("glGetError");
            assert!(!gl_get_error_ptr.is_null(), "glGetError must resolve");
            let gl_get_error: unsafe extern "C" fn() -> u32 =
                unsafe { std::mem::transmute(gl_get_error_ptr) };
            for (label, wid) in [("primary", WindowId::PRIMARY), ("popup", popup_id)] {
                app.make_current(wid).expect("make_current for glGetError");
                let err = unsafe { gl_get_error() };
                assert_eq!(err, 0, "unexpected GL error on {label} window: 0x{err:x}");
            }
        }
        Err(PlatformError::EglError(code)) if !require_gl33 => eprintln!(
            "skipping GL 3.3 Core Renderer2D readback (no OpenGL 3.3+ WGL driver available; code={code})"
        ),
        Err(PlatformError::EglError(code)) => panic!(
            "GL 3.3 Core frame failed on Windows with CI/GEDK_WINDOWS_MESA_DIR set (code={code})"
        ),
        Err(other) => panic!("unexpected frame error on Windows: {other}"),
    }
    if app.testing().seam_implementations().display.1
        == gedk_platform::testing::Implementation::Rust
    {
        rust_native_contract(&mut app, primary_hwnd);
        draw_and_read_back(
            &mut renderer,
            &mut app,
            WindowId::PRIMARY,
            [0.1, 0.2, 0.3, 1.],
            "after-offscreen",
            |frame| frame.draw_rect(Rect::new(20., 20., 100., 60.), [0.9, 0.2, 0.1, 1.]),
        )
        .expect("live renderer after offscreen context");
    }
    drop(renderer);

    app.destroy_window(popup_id)
        .expect("destroy popup window cleanly");
    let _ = app.poll_events().expect("final poll_events");
}

// Exercise native messages rather than the C++ test-injection facade.
fn rust_native_contract(app: &mut PlatformApp, hwnd: HWND) {
    use gedk_platform::{CursorShape, KeyLocation, POINTER_BUTTON_LEFT, PlatformEvent};
    use std::time::Duration;
    use windows_sys::Win32::UI::WindowsAndMessaging::*;
    let _ = app.poll_platform_events().unwrap();
    unsafe {
        SendMessageW(hwnd.0, WM_KEYDOWN, 0x41, 0x001e0001);
        SendMessageW(hwnd.0, WM_CHAR, 0x61, 0x001e0001);
        SendMessageW(hwnd.0, WM_KEYUP, 0x41, 0xc01e0001);
        SendMessageW(hwnd.0, WM_KEYDOWN, 0x11, 0x011d0001);
        SendMessageW(hwnd.0, WM_KEYUP, 0x11, 0xc11d0001);
        SendMessageW(hwnd.0, WM_CHAR, 0xd83d, 0);
        SendMessageW(hwnd.0, WM_CHAR, 0xde80, 0);
        SendMessageW(hwnd.0, WM_MOUSEMOVE, 0, (24 << 16) | 16);
        SendMessageW(hwnd.0, WM_LBUTTONDOWN, 1, (24 << 16) | 16);
        SendMessageW(hwnd.0, WM_LBUTTONUP, 0, (24 << 16) | 16);
    }
    let events = app.poll_platform_events().unwrap();
    assert!(events.iter().any(|e| matches!(
        e,
        PlatformEvent::Key {
            keycode: 65,
            physical_keycode: 65,
            unicode: Some('a'),
            pressed: true,
            ..
        }
    )));
    assert!(events.iter().any(|e| matches!(
        e,
        PlatformEvent::Key {
            keycode: 0x400016,
            location: KeyLocation::Right,
            ..
        }
    )));
    assert!(
        events
            .iter()
            .any(|e| matches!(e, PlatformEvent::TextInput { text, .. } if text == "🚀"))
    );
    assert!(events.iter().any(|e| matches!(
        e,
        PlatformEvent::PointerButton {
            button: POINTER_BUTTON_LEFT,
            pressed: true,
            ..
        }
    )));

    unsafe {
        ShowWindow(hwnd.0, SW_HIDE);
    }
    assert_eq!(unsafe { IsWindowVisible(hwnd.0) }, 0);
    app.set_window_decorated(WindowId::PRIMARY, false).unwrap();
    assert_eq!(
        unsafe { IsWindowVisible(hwnd.0) },
        0,
        "style changes preserve hidden windows"
    );
    app.set_window_decorated(WindowId::PRIMARY, true).unwrap();
    unsafe {
        ShowWindow(hwnd.0, SW_SHOW);
    }
    assert_ne!(unsafe { IsWindowVisible(hwnd.0) }, 0);
    app.set_clipboard("Rust clipboard 🚀").unwrap();
    assert!(app.has_clipboard().unwrap());
    assert_eq!(app.clipboard().unwrap(), "Rust clipboard 🚀");
    let displays = app.displays().unwrap();
    assert!(
        displays
            .iter()
            .any(|d| d.id == app.primary_display().unwrap())
    );
    assert!(
        displays
            .iter()
            .any(|d| d.id == app.window_current_display(WindowId::PRIMARY).unwrap())
    );
    app.set_cursor_shape(CursorShape::BDiagSize).unwrap();
    assert_eq!(app.cursor_shape().unwrap(), CursorShape::BDiagSize);
    app.set_cursor_shape(CursorShape::Arrow).unwrap();
    app.set_ime_active(WindowId::PRIMARY, true).unwrap();
    unsafe {
        SendMessageW(hwnd.0, WM_IME_STARTCOMPOSITION, 0, 0);
        SendMessageW(hwnd.0, WM_IME_CHAR, '界' as usize, 0);
        SendMessageW(hwnd.0, WM_IME_ENDCOMPOSITION, 0, 0);
    }
    assert!(
        !app.poll_platform_events()
            .unwrap()
            .iter()
            .any(|e| matches!(e, PlatformEvent::TextInput { text, .. } if text == "界"))
    );
    // Focus loss during an active IME composition must cancel composing state so
    // ordinary WM_KEYDOWN / WM_CHAR typing works immediately once focus returns.
    unsafe {
        SendMessageW(hwnd.0, WM_IME_STARTCOMPOSITION, 0, 0);
        SendMessageW(hwnd.0, WM_KILLFOCUS, 0, 0);
        SendMessageW(hwnd.0, WM_SETFOCUS, 0, 0);
        SendMessageW(hwnd.0, WM_KEYDOWN, 0x42, 0x00300001);
        SendMessageW(hwnd.0, WM_CHAR, 0x62, 0x00300001);
        SendMessageW(hwnd.0, WM_KEYUP, 0x42, 0xc0300001);
    }
    let post_focus_events = app.poll_platform_events().unwrap();
    assert!(
        post_focus_events.iter().any(|e| matches!(
            e,
            PlatformEvent::Key {
                keycode: 66,
                unicode: Some('b'),
                pressed: true,
                ..
            }
        )),
        "expected Key('b') after IME focus-loss recovery, got: {post_focus_events:?}"
    );
    assert!(
        post_focus_events
            .iter()
            .any(|e| matches!(e, PlatformEvent::TextInput { text, .. } if text == "b")),
        "expected TextInput(\"b\") after IME focus-loss recovery, got: {post_focus_events:?}"
    );
    app.set_ime_active(WindowId::PRIMARY, false).unwrap();

    // The offscreen renderer takes a separate WGL context. Returning to a live window
    // must rebind both context and DC before reusing the renderer's shared VAOs.
    let mut offscreen = gedk_renderer::OffscreenGlRenderer::new().unwrap();
    offscreen
        .render_scene(
            &gedk_platform::Scene::default(),
            32,
            32,
            1.,
            [0.2, 0.3, 0.4, 1.],
        )
        .unwrap();
    drop(offscreen);
    app.make_current(WindowId::PRIMARY).unwrap();
    let wake = app.waker().unwrap();
    let background = std::thread::spawn(move || {
        wake.wake();
    });
    app.wait_events(Some(Duration::from_secs(1))).unwrap();
    background.join().unwrap();
}
