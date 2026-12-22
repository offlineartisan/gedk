#![cfg(all(target_os = "windows", feature = "accessibility"))]

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use gedk_platform::testing::{NotoFont, load_noto_font_bytes};
use gedk_platform::{
    AccessibilityActionKind, AccessibilityMode, AccessibilityRole, Backend, Event, PlatformApp,
    PlatformConfig, Rect, TextDirection, WindowId,
};
use windows::Win32::Foundation::HWND;
use windows::Win32::System::Com::{
    CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx, CoUninitialize,
};
use windows::Win32::System::Variant::VARIANT;
use windows::Win32::UI::Accessibility::{
    CUIAutomation, IUIAutomation, IUIAutomationInvokePattern, TreeScope_Descendants,
    UIA_ButtonControlTypeId, UIA_InvokePatternId, UIA_NamePropertyId,
};
use windows::Win32::UI::WindowsAndMessaging::FindWindowW;
use windows::core::PCWSTR;

fn to_wide_null(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

#[test]
fn windows_live_uia_round_trip() {
    let pid = std::process::id();
    let title = format!("gedk-platform-win-a11y-{pid}");

    let mut app = PlatformApp::new(PlatformConfig {
        backend: Backend::Auto,
        accessibility_mode: AccessibilityMode::Auto,
        title: title.clone(),
        width: 480,
        height: 320,
        resizable: true,
        ..Default::default()
    })
    .expect("PlatformApp::new(Backend::Auto, AccessibilityMode::Auto) on Windows");

    assert_eq!(app.active_backend(), Backend::Windows);
    assert!(app.is_accessibility_supported());

    // Build a tree with an invokable button and a shaped text field.
    let mut text_engine = app.text_engine();
    let latin_font = text_engine
        .load_font_bytes(
            &load_noto_font_bytes(NotoFont::Latin)
                .expect("load system Latin font for Windows UIA text field"),
        )
        .expect("register Latin font");
    let mut shaped = text_engine
        .create_shaped_text(TextDirection::Ltr)
        .expect("create shaped text");
    shaped
        .add_string("Windows UIA Ready", latin_font, 18, Some("en"), None)
        .expect("add string");
    shaped.shape().expect("shape text");

    let button_id = {
        let mut tree = app.accessibility_tree(WindowId::PRIMARY);
        let root = tree.root().expect("primary window accessibility root");
        tree.set_name(root, &title).unwrap();
        tree.set_bounds(root, Rect::new(0.0, 0.0, 480.0, 320.0))
            .unwrap();

        let btn = tree
            .create_sub_element(root, AccessibilityRole::Button, None)
            .expect("create button element");
        tree.set_name(btn, "Play Audio").unwrap();
        tree.set_bounds(btn, Rect::new(24.0, 24.0, 140.0, 36.0))
            .unwrap();
        tree.add_action(btn, AccessibilityActionKind::Click)
            .unwrap();
        tree.set_focus(btn).unwrap();

        let tf = tree
            .create_sub_element(root, AccessibilityRole::TextField, None)
            .expect("create text field element");
        tree.set_name(tf, "Status Field").unwrap();
        tree.set_bounds(tf, Rect::new(24.0, 80.0, 300.0, 36.0))
            .unwrap();
        let _line = tree
            .create_text_edit_elements(tf, &shaped, 24.0, None, true)
            .expect("create shaped text edit accessibility elements");

        tree.commit().expect("commit accessibility tree");
        btn
    };

    let _ = app.poll_events().expect("initial poll_events");

    let title_w = to_wide_null(&title);
    let hwnd = unsafe { FindWindowW(PCWSTR::null(), PCWSTR(title_w.as_ptr())) }
        .expect("FindWindowW must locate the native Win32 HWND");
    assert!(!hwnd.is_invalid());
    let raw_hwnd = hwnd.0 as usize;

    // Query Windows UI Automation from a background MTA thread (per Microsoft UIA threading
    // guidance) while the UI thread pumps Win32 messages in poll_events(). This exercises
    // synchronous WM_GETOBJECT initial tree activation AND cross-thread COM action dispatch.
    let worker_done = Arc::new(AtomicBool::new(false));
    let worker_done_bg = Arc::clone(&worker_done);

    let uia_thread = std::thread::spawn(move || -> std::result::Result<(), String> {
        struct ComGuard;
        impl Drop for ComGuard {
            fn drop(&mut self) {
                unsafe { CoUninitialize() };
            }
        }

        let hr = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
        if hr.is_err() {
            return Err(format!("CoInitializeEx failed: {hr:?}"));
        }
        let _com = ComGuard;

        let uia: IUIAutomation =
            unsafe { CoCreateInstance(&CUIAutomation, None, CLSCTX_INPROC_SERVER) }
                .map_err(|e| format!("CoCreateInstance(CUIAutomation) failed: {e}"))?;

        let target_hwnd = HWND(raw_hwnd as *mut core::ffi::c_void);
        let root_el = unsafe { uia.ElementFromHandle(target_hwnd) }
            .map_err(|e| format!("IUIAutomation::ElementFromHandle failed: {e}"))?;

        let name_val = VARIANT::from("Play Audio");
        let name_cond = unsafe { uia.CreatePropertyCondition(UIA_NamePropertyId, &name_val) }
            .map_err(|e| format!("CreatePropertyCondition failed: {e}"))?;

        let btn_el = unsafe { root_el.FindFirst(TreeScope_Descendants, &name_cond) }
            .map_err(|e| format!("FindFirst('Play Audio') failed: {e}"))?;

        let exposed_name = unsafe { btn_el.CurrentName() }
            .map_err(|e| format!("CurrentName failed: {e}"))?
            .to_string();
        if exposed_name != "Play Audio" {
            return Err(format!(
                "expected button name 'Play Audio', got {exposed_name:?}"
            ));
        }

        let control_type = unsafe { btn_el.CurrentControlType() }
            .map_err(|e| format!("CurrentControlType failed: {e}"))?;
        if control_type != UIA_ButtonControlTypeId {
            return Err(format!(
                "expected UIA_ButtonControlTypeId ({:?}), got {:?}",
                UIA_ButtonControlTypeId, control_type
            ));
        }

        let invoke: IUIAutomationInvokePattern =
            unsafe { btn_el.GetCurrentPatternAs(UIA_InvokePatternId) }
                .map_err(|e| format!("GetCurrentPatternAs(UIA_InvokePatternId) failed: {e}"))?;
        unsafe { invoke.Invoke() }
            .map_err(|e| format!("IUIAutomationInvokePattern::Invoke failed: {e}"))?;

        worker_done_bg.store(true, Ordering::Release);
        Ok(())
    });

    let deadline = Instant::now() + Duration::from_secs(10);
    let mut got_click = false;
    while Instant::now() < deadline {
        let events = app.poll_events().expect("poll_events during UIA roundtrip");
        for ev in events {
            if let Event::AccessibilityAction {
                window_id,
                target,
                action,
                ..
            } = ev
                && window_id == WindowId::PRIMARY
                && target == button_id
                && action == AccessibilityActionKind::Click
            {
                got_click = true;
            }
        }
        if got_click && worker_done.load(Ordering::Acquire) {
            break;
        }
        std::thread::sleep(Duration::from_millis(10));
    }

    let worker_res = uia_thread.join().expect("UIA worker thread must not panic");
    if let Err(err) = worker_res {
        panic!("Windows UI Automation query/invoke failed: {err}");
    }

    assert!(
        app.is_screen_reader_active(),
        "app.is_screen_reader_active() must be true after Windows UIA activates the window"
    );
    assert!(
        got_click,
        "expected Event::AccessibilityAction(Click) on button {:?} after UIA Invoke()",
        button_id
    );
}
