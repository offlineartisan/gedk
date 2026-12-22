#![cfg(target_os = "windows")]

mod live;

use std::ffi::c_void;
use std::ptr;
use std::sync::atomic::{AtomicUsize, Ordering};

const HOST_PING: u32 = 0x8007;
static HOST_PINGS: AtomicUsize = AtomicUsize::new(0);

use live::draw_and_read_back;
use gedk_platform::{
    AccessibilityMode, Backend, Event, ForeignParent, PlatformApp, PlatformConfig, PlatformError,
    PrimaryWindowMode, Rect, WindowConfig, WindowFlags, WindowId,
};
use gedk_renderer::Renderer2D;
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, GWL_STYLE, GetWindowLongPtrW,
    IsWindowVisible, MSG, PM_REMOVE, PeekMessageW, RegisterClassW, SW_SHOWNOACTIVATE, ShowWindow,
    TranslateMessage, UnregisterClassW, WINDOW_EX_STYLE, WNDCLASSW, WS_CHILD, WS_OVERLAPPEDWINDOW,
    WS_VISIBLE,
};
use windows::core::PCWSTR;

fn to_wide_null(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

unsafe extern "system" fn host_wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    if msg == HOST_PING {
        HOST_PINGS.fetch_add(1, Ordering::Relaxed);
        return LRESULT(0);
    }
    unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
}

fn pump_host_messages() {
    let mut msg = MSG::default();
    unsafe {
        while PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE).as_bool() {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }
}

#[test]
fn windows_live_hosted_embedding_and_abrupt_destroy() {
    let pid = std::process::id();
    let hinst = unsafe { GetModuleHandleW(None).expect("GetModuleHandleW") };
    let class_name = to_wide_null(&format!("OkitFakeDawHost_{pid}"));

    let wc = WNDCLASSW {
        lpfnWndProc: Some(host_wnd_proc),
        hInstance: hinst.into(),
        lpszClassName: PCWSTR(class_name.as_ptr()),
        ..Default::default()
    };
    let atom = unsafe { RegisterClassW(&wc) };
    assert_ne!(atom, 0, "RegisterClassW for fake DAW host failed");

    let daw_title = to_wide_null(&format!("Fake DAW Host {pid}"));
    let host_hwnd = unsafe {
        CreateWindowExW(
            WINDOW_EX_STYLE(0),
            PCWSTR(class_name.as_ptr()),
            PCWSTR(daw_title.as_ptr()),
            WS_OVERLAPPEDWINDOW | WS_VISIBLE,
            40,
            40,
            720,
            360,
            None,
            None,
            Some(hinst.into()),
            None,
        )
        .expect("CreateWindowExW fake DAW top-level")
    };
    let slot_a = unsafe {
        CreateWindowExW(
            WINDOW_EX_STYLE(0),
            PCWSTR(class_name.as_ptr()),
            PCWSTR::null(),
            WS_CHILD | WS_VISIBLE,
            10,
            10,
            300,
            240,
            Some(host_hwnd),
            None,
            Some(hinst.into()),
            None,
        )
        .expect("CreateWindowExW slot_a")
    };
    let slot_b = unsafe {
        CreateWindowExW(
            WINDOW_EX_STYLE(0),
            PCWSTR(class_name.as_ptr()),
            PCWSTR::null(),
            WS_CHILD | WS_VISIBLE,
            330,
            10,
            300,
            240,
            Some(host_hwnd),
            None,
            Some(hinst.into()),
            None,
        )
        .expect("CreateWindowExW slot_b")
    };
    unsafe {
        let _ = ShowWindow(host_hwnd, SW_SHOWNOACTIVATE);
    }
    pump_host_messages();

    let mut app = PlatformApp::new(PlatformConfig {
        backend: Backend::Auto,
        accessibility_mode: if cfg!(feature = "accessibility") {
            AccessibilityMode::Auto
        } else {
            AccessibilityMode::Disabled
        },
        title: format!("gp-win-hidden-primary-{pid}"),
        app_id: None,
        width: 320,
        height: 240,
        resizable: true,
        primary_window_mode: PrimaryWindowMode::Hidden,
        host_pumped: true,
    })
    .expect("PlatformApp::new(Hidden, host_pumped=true) on Windows");

    assert_eq!(app.active_backend(), Backend::Windows);
    assert_eq!(app.primary_window_mode(), PrimaryWindowMode::Hidden);
    assert!(app.is_host_pumped());
    assert!(matches!(
        app.make_current(WindowId::PRIMARY),
        Err(PlatformError::InvalidWindow(0))
    ));

    // The plug-in's poll must leave the DAW's native queue to its own event loop.
    unsafe {
        windows::Win32::UI::WindowsAndMessaging::PostMessageW(
            Some(host_hwnd),
            HOST_PING,
            WPARAM(0),
            LPARAM(0),
        )
        .unwrap();
    }
    app.poll_events().unwrap();
    assert_eq!(HOST_PINGS.load(Ordering::Relaxed), 0);
    pump_host_messages();
    assert_eq!(HOST_PINGS.load(Ordering::Relaxed), 1);

    // Bogus HWND must return InvalidWindowConfig.
    assert!(matches!(
        app.create_window(WindowConfig {
            title: "bogus-hwnd".to_string(),
            width: 200,
            height: 150,
            foreign_parent: Some(ForeignParent::Win32(0xDEADusize as *mut c_void)),
            ..Default::default()
        }),
        Err(PlatformError::InvalidWindowConfig(_))
    ));

    let win_a = app
        .create_window(WindowConfig {
            title: "win-slot-a".to_string(),
            width: 300,
            height: 240,
            foreign_parent: Some(ForeignParent::Win32(slot_a.0)),
            ..Default::default()
        })
        .expect("embed win_a into slot_a");
    let win_b = app
        .create_window(WindowConfig {
            title: "win-slot-b".to_string(),
            width: 300,
            height: 240,
            foreign_parent: Some(ForeignParent::Win32(slot_b.0)),
            ..Default::default()
        })
        .expect("embed win_b into slot_b");

    // Programmatic resize updates metrics synchronously.
    app.set_window_size(win_a, 340, 260)
        .expect("set_window_size on embedded Win32 child");
    assert_eq!(
        app.window_metrics(win_a)
            .expect("win_a metrics")
            .logical_size,
        (340, 260)
    );

    // Breakout popup anchored to embedded child.
    let popup_id = app
        .create_window(WindowConfig {
            title: "win-embedded-popup".to_string(),
            width: 160,
            height: 80,
            flags: WindowFlags::POPUP | WindowFlags::NO_FOCUS,
            parent: Some(win_a),
            anchor: Some(Rect::new(16.0, 16.0, 80.0, 24.0)),
            ..Default::default()
        })
        .expect("create breakout popup anchored to embedded Win32 child");
    app.destroy_window(popup_id).expect("destroy popup");

    // Render into both embedded windows (skip cleanly if no GL 3.3 WGL driver on headless host).
    let mut renderer = Renderer2D::new(&app).expect("Renderer2D::new on Windows");
    draw_and_read_back(
        &mut renderer,
        &mut app,
        win_a,
        [0.1, 0.2, 0.3, 1.0],
        "win_a",
        |frame| frame.draw_rect(Rect::new(16.0, 16.0, 100.0, 60.0), [0.9, 0.3, 0.2, 1.0]),
    )
    .expect("render first hosted child");
    draw_and_read_back(
        &mut renderer,
        &mut app,
        win_b,
        [0.2, 0.1, 0.3, 1.0],
        "win_b",
        |frame| frame.draw_rect(Rect::new(16.0, 16.0, 100.0, 60.0), [0.2, 0.8, 0.4, 1.0]),
    )
    .expect("render second hosted child");

    // Abrupt host parent destruction without calling destroy_window first.
    let _ = unsafe { DestroyWindow(slot_a) };
    pump_host_messages();
    let events = app
        .poll_events()
        .expect("poll_events after abrupt slot_a DestroyWindow");
    assert!(
        events
            .iter()
            .any(|ev| matches!(ev, Event::WindowDestroyed { window_id } if *window_id == win_a)),
        "expected Event::WindowDestroyed for win_a, got: {events:?}"
    );
    assert!(matches!(
        app.window_metrics(win_a),
        Err(PlatformError::InvalidWindow(_))
    ));
    assert!(app.destroy_window(win_a).is_ok());
    assert!(matches!(
        app.destroy_window(win_a),
        Err(PlatformError::InvalidWindow(_))
    ));

    // Sibling win_b remains intact.
    assert!(app.window_metrics(win_b).is_ok());
    app.destroy_window(win_b).expect("destroy win_b");

    drop(renderer);
    drop(app);

    let _ = unsafe { DestroyWindow(host_hwnd) };
    let _ = unsafe { UnregisterClassW(PCWSTR(class_name.as_ptr()), Some(hinst.into())) };
    let _ = (
        IsWindowVisible,
        GetWindowLongPtrW,
        GWL_STYLE,
        ptr::null::<u8>(),
    );
}
