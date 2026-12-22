#![cfg(all(target_os = "windows", feature = "accessibility"))]
//! Wine-compatible live Windows UI Automation test.
//!
//! Wine 11.20 implements `IUIAutomation::ElementFromHandle`, `CurrentName`, and
//! `CurrentControlType` (routing through `WM_GETOBJECT` into AccessKit's live
//! `IRawElementProviderSimple` provider), while returning `E_NOTIMPL` for
//! `CreatePropertyCondition` (String/Int) and client-side pattern retrieval
//! (`GetCurrentPatternAs` / `GetCurrentPattern` / `InvokePattern_Invoke`), and
//! leaving stack out-pointers uninitialized inside `uia_provider_navigate`.
//!
//! This test verifies BOTH:
//! 1. Live `IUIAutomation::ElementFromHandle` -> synchronous `WM_GETOBJECT`
//!    activation of AccessKit's `SubclassingAdapter`, `is_screen_reader_active()`,
//!    root `CurrentName` / `CurrentControlType`, and live post-commit name updates;
//! 2. Direct provider-side traversal and invocation on the exact live
//!    `IRawElementProviderSimple` returned by `WM_GETOBJECT` using pre-zeroed
//!    stack out-pointers: `IRawElementProviderFragment::Navigate(FirstChild /
//!    NextSibling)`, `GetPropertyValue(Name / ControlType)` for both the button
//!    and shaped text field, and `GetPatternProvider(UIA_InvokePatternId)` ->
//!    `IInvokeProvider::Invoke()` delivering `Event::AccessibilityAction(Click)`
//!    back to `PlatformApp::poll_events()`.
//!
//! Full client-side `IUIAutomation::CreatePropertyCondition` +
//! `IUIAutomationInvokePattern` round-trip remains in `windows_live_accessibility`
//! for native Windows hosts/runners.

use std::ffi::{CStr, c_void};
use std::ptr::null_mut;
use std::sync::atomic::{AtomicBool, AtomicPtr, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use gedk_platform::testing::{NotoFont, load_noto_font_bytes};
use gedk_platform::{
    AccessibilityActionKind, AccessibilityMode, AccessibilityRole, Backend, Event, PlatformApp,
    PlatformConfig, Rect, TextDirection, WindowId,
};
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::System::Com::{
    CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx, CoUninitialize,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Memory::{PAGE_PROTECTION_FLAGS, PAGE_READWRITE, VirtualProtect};
use windows::Win32::System::Variant::{VT_BSTR, VT_I4};
use windows::Win32::UI::Accessibility::{
    CUIAutomation, IInvokeProvider, IRawElementProviderFragment, IRawElementProviderSimple,
    IUIAutomation, NavigateDirection_FirstChild, NavigateDirection_NextSibling,
    UIA_ButtonControlTypeId, UIA_ControlTypePropertyId, UIA_EditControlTypeId, UIA_InvokePatternId,
    UIA_NamePropertyId, UIA_WindowControlTypeId,
};
use windows::Win32::UI::WindowsAndMessaging::FindWindowW;
use windows::core::{IUnknown, Interface, PCWSTR};

fn to_wide_null(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

type UiaReturnRawElementProviderFn =
    unsafe extern "system" fn(HWND, WPARAM, LPARAM, *mut c_void) -> LRESULT;

static ORIG_UIA_RETURN_PROVIDER: AtomicPtr<c_void> = AtomicPtr::new(null_mut());
static CAPTURE_TARGET_HWND: AtomicUsize = AtomicUsize::new(0);
static CAPTURED_ROOT_PROVIDER: Mutex<Option<usize>> = Mutex::new(None);

unsafe extern "system" fn spy_uia_return_raw_element_provider(
    hwnd: HWND,
    wparam: WPARAM,
    lparam: LPARAM,
    el: *mut c_void,
) -> LRESULT {
    let target = CAPTURE_TARGET_HWND.load(Ordering::Acquire);
    if !el.is_null()
        && (target == 0 || hwnd.0 as usize == target)
        && let Ok(mut slot) = CAPTURED_ROOT_PROVIDER.lock()
        && slot.is_none()
        && let Some(prov) = unsafe { IRawElementProviderSimple::from_raw_borrowed(&el) }
    {
        // Clone calls AddRef() so we own an independent COM reference.
        let owned = prov.clone();
        *slot = Some(owned.into_raw() as usize);
    }
    let orig_ptr = ORIG_UIA_RETURN_PROVIDER.load(Ordering::Acquire);
    assert!(
        !orig_ptr.is_null(),
        "original UiaReturnRawElementProvider pointer must be initialized"
    );
    let orig: UiaReturnRawElementProviderFn = unsafe { std::mem::transmute(orig_ptr) };
    unsafe { orig(hwnd, wparam, lparam, el) }
}

/// Scoped RAII guard that patches this test executable's own PE64 IAT slot for
/// `uiautomationcore.dll!UiaReturnRawElementProvider` so we capture the exact
/// live `IRawElementProviderSimple` produced by `accesskit_windows` during
/// `WM_GETOBJECT` while still forwarding through to the real Win32/Wine API.
struct UiaProviderSpyGuard {
    iat_slot: *mut *mut c_void,
    orig_fn: *mut c_void,
}

impl UiaProviderSpyGuard {
    unsafe fn install(target_hwnd: HWND) -> Result<Self, String> {
        CAPTURE_TARGET_HWND.store(target_hwnd.0 as usize, Ordering::Release);
        *CAPTURED_ROOT_PROVIDER.lock().unwrap() = None;

        let module = unsafe { GetModuleHandleW(PCWSTR::null()) }
            .map_err(|e| format!("GetModuleHandleW(NULL) failed: {e}"))?;
        let base = module.0 as *const u8;

        // Parse PE64 DOS/NT headers and import directory in our own executable image.
        let e_magic = unsafe { *(base as *const u16) };
        if e_magic != 0x5A4D {
            return Err(format!("unexpected DOS magic 0x{e_magic:04x}"));
        }
        let e_lfanew = unsafe { *(base.add(0x3C) as *const i32) } as usize;
        let nt_sig = unsafe { *(base.add(e_lfanew) as *const u32) };
        if nt_sig != 0x0000_4550 {
            return Err(format!("unexpected NT signature 0x{nt_sig:08x}"));
        }
        let opt_magic = unsafe { *(base.add(e_lfanew + 0x18) as *const u16) };
        if opt_magic != 0x020B {
            return Err(format!("expected PE32+ (0x020b), got 0x{opt_magic:04x}"));
        }

        // DataDirectory[1] (IMAGE_DIRECTORY_ENTRY_IMPORT) sits at OptionalHeader + 0x78 for PE32+.
        let import_rva = unsafe { *(base.add(e_lfanew + 0x18 + 0x78) as *const u32) } as usize;
        if import_rva == 0 {
            return Err("executable has no PE import directory".to_string());
        }

        #[repr(C)]
        struct ImageImportDescriptor {
            original_first_thunk: u32,
            time_date_stamp: u32,
            forwarder_chain: u32,
            name: u32,
            first_thunk: u32,
        }

        let mut desc = unsafe { base.add(import_rva) as *const ImageImportDescriptor };
        while unsafe { (*desc).name } != 0 {
            let dll_name = unsafe { CStr::from_ptr(base.add((*desc).name as usize) as *const i8) }
                .to_string_lossy();
            if dll_name.eq_ignore_ascii_case("uiautomationcore.dll") {
                let lookup_rva = if unsafe { (*desc).original_first_thunk } != 0 {
                    unsafe { (*desc).original_first_thunk as usize }
                } else {
                    unsafe { (*desc).first_thunk as usize }
                };
                let iat_rva = unsafe { (*desc).first_thunk as usize };
                let mut lookup = unsafe { base.add(lookup_rva) as *const u64 };
                let mut iat = unsafe { base.add(iat_rva) as *mut *mut c_void };

                while unsafe { *lookup } != 0 {
                    let thunk = unsafe { *lookup };
                    // Ordinal imports have bit 63 set; skip them.
                    if (thunk & (1u64 << 63)) == 0 {
                        let name_rva = (thunk & 0x7FFF_FFFF) as usize;
                        // IMAGE_IMPORT_BY_NAME: u16 hint followed by NUL-terminated ASCII name.
                        let fn_name =
                            unsafe { CStr::from_ptr(base.add(name_rva + 2) as *const i8) }
                                .to_string_lossy();
                        if fn_name == "UiaReturnRawElementProvider" {
                            let orig_fn = unsafe { *iat };
                            ORIG_UIA_RETURN_PROVIDER.store(orig_fn, Ordering::Release);

                            let mut old_protect = PAGE_PROTECTION_FLAGS(0);
                            unsafe {
                                VirtualProtect(
                                    iat as *const c_void,
                                    std::mem::size_of::<*mut c_void>(),
                                    PAGE_READWRITE,
                                    &mut old_protect,
                                )
                            }
                            .map_err(|e| format!("VirtualProtect(RW) on IAT failed: {e}"))?;

                            unsafe {
                                *iat =
                                    spy_uia_return_raw_element_provider as *const () as *mut c_void;
                            }

                            let mut ignored = PAGE_PROTECTION_FLAGS(0);
                            let _ = unsafe {
                                VirtualProtect(
                                    iat as *const c_void,
                                    std::mem::size_of::<*mut c_void>(),
                                    old_protect,
                                    &mut ignored,
                                )
                            };

                            return Ok(Self {
                                iat_slot: iat,
                                orig_fn,
                            });
                        }
                    }
                    lookup = unsafe { lookup.add(1) };
                    iat = unsafe { iat.add(1) };
                }
            }
            desc = unsafe { desc.add(1) };
        }

        Err(
            "could not locate uiautomationcore.dll!UiaReturnRawElementProvider in PE IAT"
                .to_string(),
        )
    }
}

impl Drop for UiaProviderSpyGuard {
    fn drop(&mut self) {
        let mut old_protect = PAGE_PROTECTION_FLAGS(0);
        if unsafe {
            VirtualProtect(
                self.iat_slot as *const c_void,
                std::mem::size_of::<*mut c_void>(),
                PAGE_READWRITE,
                &mut old_protect,
            )
        }
        .is_ok()
        {
            unsafe {
                *self.iat_slot = self.orig_fn;
            }
            let mut ignored = PAGE_PROTECTION_FLAGS(0);
            let _ = unsafe {
                VirtualProtect(
                    self.iat_slot as *const c_void,
                    std::mem::size_of::<*mut c_void>(),
                    old_protect,
                    &mut ignored,
                )
            };
        }
    }
}

/// Calls `IRawElementProviderFragment::Navigate` directly via the COM vtable
/// with a pre-zeroed stack out-pointer (`*mut c_void = null_mut()`), matching
/// the Windows COM convention and avoiding Wine 11.20's uninitialized stack
/// out-pointer fault in `uia_provider_navigate`.
unsafe fn navigate_fragment(
    frag: &IRawElementProviderFragment,
    direction: windows::Win32::UI::Accessibility::NavigateDirection,
) -> Result<Option<IRawElementProviderFragment>, String> {
    let mut out_raw: *mut c_void = null_mut();
    let hr = unsafe { (Interface::vtable(frag).Navigate)(frag.as_raw(), direction, &mut out_raw) };
    if hr.is_err() {
        return Err(format!(
            "IRawElementProviderFragment::Navigate({direction:?}) failed: {hr:?}"
        ));
    }
    if out_raw.is_null() {
        return Ok(None);
    }
    Ok(Some(unsafe {
        IRawElementProviderFragment::from_raw(out_raw)
    }))
}

/// Calls `IRawElementProviderSimple::GetPatternProvider` directly via the COM
/// vtable with a pre-zeroed stack out-pointer.
unsafe fn get_pattern_provider(
    simple: &IRawElementProviderSimple,
    pattern_id: windows::Win32::UI::Accessibility::UIA_PATTERN_ID,
) -> Result<Option<IUnknown>, String> {
    let mut out_raw: *mut c_void = null_mut();
    let hr = unsafe {
        (Interface::vtable(simple).GetPatternProvider)(simple.as_raw(), pattern_id, &mut out_raw)
    };
    if hr.is_err() {
        return Err(format!(
            "IRawElementProviderSimple::GetPatternProvider({pattern_id:?}) failed: {hr:?}"
        ));
    }
    if out_raw.is_null() {
        return Ok(None);
    }
    Ok(Some(unsafe { IUnknown::from_raw(out_raw) }))
}

fn read_provider_name_and_type(
    simple: &IRawElementProviderSimple,
) -> Result<(String, i32), String> {
    let name_var = unsafe { simple.GetPropertyValue(UIA_NamePropertyId) }
        .map_err(|e| format!("GetPropertyValue(Name) failed: {e}"))?;
    let name = if unsafe { name_var.Anonymous.Anonymous.vt } == VT_BSTR {
        unsafe { name_var.Anonymous.Anonymous.Anonymous.bstrVal.to_string() }
    } else {
        String::new()
    };

    let ct_var = unsafe { simple.GetPropertyValue(UIA_ControlTypePropertyId) }
        .map_err(|e| format!("GetPropertyValue(ControlType) failed: {e}"))?;
    let ct = if unsafe { ct_var.Anonymous.Anonymous.vt } == VT_I4 {
        unsafe { ct_var.Anonymous.Anonymous.Anonymous.lVal }
    } else {
        0
    };
    Ok((name, ct))
}

#[test]
fn windows_wine_uia_tree_and_wm_getobject_activation() {
    let pid = std::process::id();
    let title = format!("gedk-platform-win-wine-a11y-{pid}");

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
    if std::env::var_os("GEDK_EXPECT_NO_GL").is_some() {
        assert!(
            matches!(
                app.make_current(WindowId::PRIMARY),
                Err(gedk_platform::PlatformError::EglError(_))
            ),
            "UIA must stay usable when the core context is unavailable"
        );
    }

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

    // Install scoped spy before ElementFromHandle triggers WM_GETOBJECT on this HWND.
    let _spy_guard = unsafe { UiaProviderSpyGuard::install(hwnd) }
        .expect("install scoped UiaReturnRawElementProvider test spy");

    let initial_done = Arc::new(AtomicBool::new(false));
    let initial_done_bg = Arc::clone(&initial_done);
    let update_ready = Arc::new(AtomicBool::new(false));
    let update_ready_bg = Arc::clone(&update_ready);
    let worker_done = Arc::new(AtomicBool::new(false));
    let worker_done_bg = Arc::clone(&worker_done);

    type WorkerOutput = (String, i32, String, Vec<(String, i32)>);

    let uia_thread = std::thread::spawn(move || -> Result<WorkerOutput, String> {
        struct DoneGuard(Arc<AtomicBool>);
        impl Drop for DoneGuard {
            fn drop(&mut self) {
                self.0.store(true, Ordering::Release);
            }
        }
        struct ComGuard;
        impl Drop for ComGuard {
            fn drop(&mut self) {
                unsafe { CoUninitialize() };
            }
        }

        let _done = DoneGuard(worker_done_bg);
        let hr = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
        if hr.is_err() {
            return Err(format!("CoInitializeEx failed: {hr:?}"));
        }
        let _com = ComGuard;

        let target_hwnd = HWND(raw_hwnd as *mut core::ffi::c_void);
        let uia: IUIAutomation =
            unsafe { CoCreateInstance(&CUIAutomation, None, CLSCTX_INPROC_SERVER) }
                .map_err(|e| format!("CoCreateInstance(CUIAutomation) failed: {e}"))?;

        // 1. Live client ElementFromHandle -> triggers WM_GETOBJECT activation.
        let root_el = unsafe { uia.ElementFromHandle(target_hwnd) }
            .map_err(|e| format!("IUIAutomation::ElementFromHandle failed: {e}"))?;
        let initial_name = unsafe { root_el.CurrentName() }
            .map_err(|e| format!("CurrentName failed: {e}"))?
            .to_string();
        let control_type = unsafe { root_el.CurrentControlType() }
            .map_err(|e| format!("CurrentControlType failed: {e}"))?
            .0;

        // 2. Direct provider-side traversal & Invoke on the captured live root provider
        //    with pre-zeroed stack out-pointers.
        let root_raw = CAPTURED_ROOT_PROVIDER
            .lock()
            .unwrap()
            .take()
            .ok_or_else(|| {
                "WM_GETOBJECT did not pass an IRawElementProviderSimple to UiaReturnRawElementProvider"
                    .to_string()
            })?;
        let root_prov = unsafe { IRawElementProviderSimple::from_raw(root_raw as *mut c_void) };
        let root_frag: IRawElementProviderFragment = root_prov.cast().map_err(|e| {
            format!("root provider QueryInterface(IRawElementProviderFragment) failed: {e}")
        })?;

        let mut children = Vec::new();
        let mut invoked_button = false;
        let mut cur = unsafe { navigate_fragment(&root_frag, NavigateDirection_FirstChild) }?;
        let mut guard_count = 0usize;
        while let Some(frag) = cur {
            guard_count += 1;
            if guard_count > 64 {
                return Err("child fragment iteration exceeded safety bound".to_string());
            }
            let simple: IRawElementProviderSimple = frag.cast().map_err(|e| {
                format!("child QueryInterface(IRawElementProviderSimple) failed: {e}")
            })?;
            let (child_name, child_ct) = read_provider_name_and_type(&simple)?;
            if child_name == "Play Audio" && child_ct == UIA_ButtonControlTypeId.0 {
                let pat_unk = unsafe { get_pattern_provider(&simple, UIA_InvokePatternId) }?
                    .ok_or_else(|| {
                        "button provider returned NULL for GetPatternProvider(UIA_InvokePatternId)"
                            .to_string()
                    })?;
                let invoke: IInvokeProvider = pat_unk
                    .cast()
                    .map_err(|e| format!("QueryInterface(IInvokeProvider) failed: {e}"))?;
                unsafe { invoke.Invoke() }
                    .map_err(|e| format!("IInvokeProvider::Invoke() failed: {e}"))?;
                invoked_button = true;
            }
            children.push((child_name, child_ct));
            cur = unsafe { navigate_fragment(&frag, NavigateDirection_NextSibling) }?;
        }

        if !invoked_button {
            return Err(format!(
                "did not find and invoke 'Play Audio' button via Navigate(FirstChild/NextSibling); saw: {children:?}"
            ));
        }

        // 3. Synchronize with UI thread to verify live post-commit name update over COM.
        initial_done_bg.store(true, Ordering::Release);
        let wait_deadline = Instant::now() + Duration::from_secs(5);
        while !update_ready_bg.load(Ordering::Acquire) {
            if Instant::now() >= wait_deadline {
                return Err("timed out waiting for UI thread tree update".to_string());
            }
            std::thread::sleep(Duration::from_millis(5));
        }

        let updated_name = unsafe { root_el.CurrentName() }
            .map_err(|e| format!("CurrentName after update failed: {e}"))?
            .to_string();

        Ok((initial_name, control_type, updated_name, children))
    });

    let updated_title = format!("{title}-updated");
    let mut pushed_update = false;
    let mut got_click = false;
    let deadline = Instant::now() + Duration::from_secs(10);
    while Instant::now() < deadline {
        let events = app
            .poll_events()
            .expect("poll_events during Wine UIA query");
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
        if initial_done.load(Ordering::Acquire) && !pushed_update {
            let mut tree = app.accessibility_tree(WindowId::PRIMARY);
            let root = tree.root().expect("primary window accessibility root");
            tree.set_name(root, &updated_title).unwrap();
            tree.commit().expect("commit updated accessibility tree");
            pushed_update = true;
            update_ready.store(true, Ordering::Release);
        }
        if worker_done.load(Ordering::Acquire) && got_click {
            break;
        }
        std::thread::sleep(Duration::from_millis(10));
    }

    let (initial_name, control_type, updated_name, children) = uia_thread
        .join()
        .expect("UIA worker thread must not panic")
        .expect("Wine-compatible UIA provider query/invoke failed");

    assert!(
        app.is_screen_reader_active(),
        "app.is_screen_reader_active() must be true after WM_GETOBJECT / ElementFromHandle activation"
    );
    assert_eq!(initial_name, title);
    assert_eq!(control_type, UIA_WindowControlTypeId.0);
    assert_eq!(updated_name, updated_title);
    assert!(
        children
            .iter()
            .any(|(name, ct)| name == "Play Audio" && *ct == UIA_ButtonControlTypeId.0),
        "expected UIA Button 'Play Audio' among direct child fragments, got: {children:?}"
    );
    assert!(
        children
            .iter()
            .any(|(name, ct)| name == "Status Field" && *ct == UIA_EditControlTypeId.0),
        "expected UIA Edit 'Status Field' among direct child fragments, got: {children:?}"
    );
    assert!(
        got_click,
        "expected Event::AccessibilityAction(Click) on button {:?} after IInvokeProvider::Invoke()",
        button_id
    );
}
