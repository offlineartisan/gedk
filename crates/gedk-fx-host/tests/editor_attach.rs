//! Integration test for attaching, resizing, and detaching real plug-in editors
//! inside a platform parent window (issue #253).
//!
//! Runs with `harness = false` so the entire native window and AppKit/Win32/X11
//! editor lifecycle executes on the process main thread.

mod common;

use std::path::Path;
use std::time::Duration;

use common::build_request;
use gedk_fx_compiler::FsModules;
use gedk_fx_host::{LoadedPlugin, WindowApi};
use gedk_fx_plugin::{PluginFormat as BuildFormat, build_plugin};

const TEST_NAME: &str = "rust_panel_editors_attach_and_detach_twice";

enum TestOutcome {
    Passed,
    Skipped(String),
}

enum HarnessAction {
    List { selected: bool },
    Run,
    FilteredOut,
}

#[cfg(windows)]
#[allow(clippy::upper_case_acronyms)]
mod platform {
    use std::ffi::c_void;
    use std::ptr;
    use std::sync::Once;
    use std::time::{Duration, Instant};

    use gedk_fx_host::ParentWindow;

    type HWND = *mut c_void;
    type HINSTANCE = *mut c_void;
    type HICON = *mut c_void;
    type HCURSOR = *mut c_void;
    type HBRUSH = *mut c_void;
    type HMENU = *mut c_void;
    type WPARAM = usize;
    type LPARAM = isize;
    type LRESULT = isize;
    type BOOL = i32;
    type ATOM = u16;

    const WS_OVERLAPPEDWINDOW: u32 = 0x00CF_0000;
    const WS_VISIBLE: u32 = 0x1000_0000;
    const PM_REMOVE: u32 = 0x0001;
    const SWP_NOMOVE: u32 = 0x0002;
    const SWP_NOZORDER: u32 = 0x0004;
    const SWP_NOACTIVATE: u32 = 0x0010;

    #[repr(C)]
    #[derive(Default, Clone, Copy)]
    struct POINT {
        x: i32,
        y: i32,
    }

    #[repr(C)]
    #[derive(Default, Clone, Copy)]
    struct RECT {
        left: i32,
        top: i32,
        right: i32,
        bottom: i32,
    }

    #[repr(C)]
    struct MSG {
        hwnd: HWND,
        message: u32,
        wparam: WPARAM,
        lparam: LPARAM,
        time: u32,
        pt: POINT,
    }

    impl Default for MSG {
        fn default() -> Self {
            Self {
                hwnd: ptr::null_mut(),
                message: 0,
                wparam: 0,
                lparam: 0,
                time: 0,
                pt: POINT::default(),
            }
        }
    }

    #[repr(C)]
    struct WNDCLASSW {
        style: u32,
        lpfn_wnd_proc: Option<unsafe extern "system" fn(HWND, u32, WPARAM, LPARAM) -> LRESULT>,
        cb_cls_extra: i32,
        cb_wnd_extra: i32,
        h_instance: HINSTANCE,
        h_icon: HICON,
        h_cursor: HCURSOR,
        hbr_background: HBRUSH,
        lpsz_menu_name: *const u16,
        lpsz_class_name: *const u16,
    }

    #[link(name = "user32")]
    unsafe extern "system" {
        fn RegisterClassW(wc: *const WNDCLASSW) -> ATOM;
        fn CreateWindowExW(
            ex_style: u32,
            class_name: *const u16,
            window_name: *const u16,
            style: u32,
            x: i32,
            y: i32,
            width: i32,
            height: i32,
            parent: HWND,
            menu: HMENU,
            instance: HINSTANCE,
            param: *mut c_void,
        ) -> HWND;
        fn AdjustWindowRectEx(rect: *mut RECT, style: u32, menu: BOOL, ex_style: u32) -> BOOL;
        fn DestroyWindow(hwnd: HWND) -> BOOL;
        fn DefWindowProcW(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT;
        fn PeekMessageW(
            msg: *mut MSG,
            hwnd: HWND,
            filter_min: u32,
            filter_max: u32,
            remove_msg: u32,
        ) -> BOOL;
        fn TranslateMessage(msg: *const MSG) -> BOOL;
        fn DispatchMessageW(msg: *const MSG) -> LRESULT;
        fn EnumChildWindows(
            parent: HWND,
            func: unsafe extern "system" fn(HWND, LPARAM) -> BOOL,
            lparam: LPARAM,
        ) -> BOOL;
        fn IsWindow(hwnd: HWND) -> BOOL;
        fn GetClientRect(hwnd: HWND, rect: *mut RECT) -> BOOL;
        fn GetWindowRect(hwnd: HWND, rect: *mut RECT) -> BOOL;
        fn SetWindowPos(
            hwnd: HWND,
            insert_after: HWND,
            x: i32,
            y: i32,
            cx: i32,
            cy: i32,
            flags: u32,
        ) -> BOOL;
    }

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetLastError() -> u32;
    }

    unsafe extern "system" fn host_wnd_proc(
        hwnd: HWND,
        msg: u32,
        wparam: WPARAM,
        lparam: LPARAM,
    ) -> LRESULT {
        unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
    }

    fn class_name_wide() -> Vec<u16> {
        "GedkHostEditorAttachTest\0".encode_utf16().collect()
    }

    fn ensure_class_registered() {
        static REGISTER: Once = Once::new();
        REGISTER.call_once(|| {
            let name = class_name_wide();
            let wc = WNDCLASSW {
                style: 0,
                lpfn_wnd_proc: Some(host_wnd_proc),
                cb_cls_extra: 0,
                cb_wnd_extra: 0,
                h_instance: ptr::null_mut(),
                h_icon: ptr::null_mut(),
                h_cursor: ptr::null_mut(),
                hbr_background: ptr::null_mut(),
                lpsz_menu_name: ptr::null(),
                lpsz_class_name: name.as_ptr(),
            };
            unsafe {
                let _ = RegisterClassW(&wc);
            }
        });
    }

    fn outer_size_for_client(width: u32, height: u32, style: u32) -> (i32, i32) {
        let mut rc = RECT {
            left: 0,
            top: 0,
            right: width as i32,
            bottom: height as i32,
        };
        unsafe {
            let _ = AdjustWindowRectEx(&mut rc, style, 0, 0);
        }
        (rc.right - rc.left, rc.bottom - rc.top)
    }

    pub struct TestParentWindow {
        hwnd: HWND,
    }

    impl TestParentWindow {
        pub fn create(width: u32, height: u32) -> Option<Self> {
            ensure_class_registered();
            let name = class_name_wide();
            let style = WS_OVERLAPPEDWINDOW | WS_VISIBLE;
            let (outer_w, outer_h) = outer_size_for_client(width, height, style);
            let hwnd = unsafe {
                CreateWindowExW(
                    0,
                    name.as_ptr(),
                    name.as_ptr(),
                    style,
                    80,
                    80,
                    outer_w,
                    outer_h,
                    ptr::null_mut(),
                    ptr::null_mut(),
                    ptr::null_mut(),
                    ptr::null_mut(),
                )
            };
            assert!(
                !hwnd.is_null(),
                "CreateWindowExW failed with GetLastError() = {}",
                unsafe { GetLastError() }
            );
            assert!(
                unsafe { IsWindow(hwnd) != 0 },
                "newly created parent HWND must report IsWindow == true"
            );
            Some(Self { hwnd })
        }

        pub fn parent_window(&self) -> ParentWindow {
            ParentWindow::Win32(self.hwnd)
        }

        pub fn pump_events(&self, dur: Duration) {
            let deadline = Instant::now() + dur;
            loop {
                self.drain_messages();
                if Instant::now() >= deadline {
                    break;
                }
                std::thread::sleep(Duration::from_millis(8));
            }
        }

        pub fn drain_messages(&self) {
            unsafe {
                let mut msg = MSG::default();
                while PeekMessageW(&mut msg, ptr::null_mut(), 0, 0, PM_REMOVE) != 0 {
                    let _ = TranslateMessage(&msg);
                    let _ = DispatchMessageW(&msg);
                }
            }
        }

        pub fn resize(&self, width: u32, height: u32) {
            let style = WS_OVERLAPPEDWINDOW | WS_VISIBLE;
            let (outer_w, outer_h) = outer_size_for_client(width, height, style);
            let ok = unsafe {
                SetWindowPos(
                    self.hwnd,
                    ptr::null_mut(),
                    0,
                    0,
                    outer_w,
                    outer_h,
                    SWP_NOMOVE | SWP_NOZORDER | SWP_NOACTIVATE,
                )
            };
            assert!(
                ok != 0,
                "SetWindowPos resize failed with GetLastError() = {}",
                unsafe { GetLastError() }
            );
        }

        pub fn client_size(&self) -> (i32, i32) {
            let mut rc = RECT::default();
            let ok = unsafe { GetClientRect(self.hwnd, &mut rc) };
            assert!(ok != 0, "GetClientRect failed");
            (rc.right - rc.left, rc.bottom - rc.top)
        }

        pub fn child_hwnds(&self) -> Vec<HWND> {
            unsafe extern "system" fn enum_proc(hwnd: HWND, lparam: LPARAM) -> BOOL {
                let list = unsafe { &mut *(lparam as *mut Vec<HWND>) };
                list.push(hwnd);
                1
            }
            let mut children: Vec<HWND> = Vec::new();
            unsafe {
                let _ = EnumChildWindows(
                    self.hwnd,
                    enum_proc,
                    (&mut children as *mut Vec<HWND>) as LPARAM,
                );
            }
            children
        }

        pub fn wait_for_child(&self, timeout: Duration) -> Option<HWND> {
            let deadline = Instant::now() + timeout;
            loop {
                self.drain_messages();
                if let Some(&child) = self.child_hwnds().first()
                    && Self::is_window(child)
                {
                    return Some(child);
                }
                if Instant::now() >= deadline {
                    return None;
                }
                std::thread::sleep(Duration::from_millis(8));
            }
        }

        pub fn wait_for_parent_and_child_size(
            &self,
            child: HWND,
            expected_parent: (u32, u32),
            expected_child: (u32, u32),
            tolerance: i32,
            timeout: Duration,
        ) -> ((i32, i32), (i32, i32)) {
            let deadline = Instant::now() + timeout;
            loop {
                self.drain_messages();
                let parent_sz = self.client_size();
                let child_sz = Self::window_size(child);
                let parent_matched = (parent_sz.0 - expected_parent.0 as i32).abs() <= tolerance
                    && (parent_sz.1 - expected_parent.1 as i32).abs() <= tolerance;
                let child_matched = (child_sz.0 - expected_child.0 as i32).abs() <= tolerance
                    && (child_sz.1 - expected_child.1 as i32).abs() <= tolerance;
                if parent_matched && child_matched {
                    return (parent_sz, child_sz);
                }
                if Instant::now() >= deadline {
                    return (parent_sz, child_sz);
                }
                std::thread::sleep(Duration::from_millis(8));
            }
        }

        pub fn wait_for_no_children(&self, previous_child: HWND, timeout: Duration) -> bool {
            let deadline = Instant::now() + timeout;
            loop {
                self.drain_messages();
                if self.child_hwnds().is_empty() && !Self::is_window(previous_child) {
                    return true;
                }
                if Instant::now() >= deadline {
                    return false;
                }
                std::thread::sleep(Duration::from_millis(8));
            }
        }

        pub fn is_window(hwnd: HWND) -> bool {
            !hwnd.is_null() && unsafe { IsWindow(hwnd) != 0 }
        }

        pub fn window_size(hwnd: HWND) -> (i32, i32) {
            let mut rc = RECT::default();
            let ok = unsafe { GetWindowRect(hwnd, &mut rc) };
            assert!(ok != 0, "GetWindowRect failed for child HWND {hwnd:?}");
            (rc.right - rc.left, rc.bottom - rc.top)
        }
    }

    impl Drop for TestParentWindow {
        fn drop(&mut self) {
            if Self::is_window(self.hwnd) {
                unsafe {
                    let _ = DestroyWindow(self.hwnd);
                }
                self.drain_messages();
            }
        }
    }
}

#[cfg(target_os = "macos")]
mod platform {
    use std::ffi::{c_char, c_void};
    use std::time::{Duration, Instant};

    use gedk_fx_host::ParentWindow;

    const NS_WINDOW_STYLE_MASK_TITLED: usize = 1 << 0;
    const NS_WINDOW_STYLE_MASK_CLOSABLE: usize = 1 << 1;
    const NS_WINDOW_STYLE_MASK_RESIZABLE: usize = 1 << 3;
    const NS_BACKING_STORE_BUFFERED: usize = 2;

    #[repr(C)]
    #[derive(Clone, Copy)]
    struct NSPoint {
        x: f64,
        y: f64,
    }

    #[repr(C)]
    #[derive(Clone, Copy)]
    struct NSSize {
        width: f64,
        height: f64,
    }

    #[repr(C)]
    #[derive(Clone, Copy)]
    struct NSRect {
        origin: NSPoint,
        size: NSSize,
    }

    #[link(name = "Foundation", kind = "framework")]
    unsafe extern "C" {}

    #[link(name = "AppKit", kind = "framework")]
    unsafe extern "C" {}

    #[link(name = "CoreFoundation", kind = "framework")]
    unsafe extern "C" {
        static kCFRunLoopDefaultMode: *const c_void;
        fn CFRunLoopRunInMode(
            mode: *const c_void,
            seconds: f64,
            return_after_source_handled: u8,
        ) -> i32;
    }

    #[link(name = "objc")]
    unsafe extern "C" {
        fn objc_getClass(name: *const c_char) -> *mut c_void;
        fn sel_registerName(name: *const c_char) -> *mut c_void;
        fn objc_msgSend();
        #[cfg(target_arch = "x86_64")]
        fn objc_msgSend_stret();
        fn objc_release(obj: *mut c_void);
    }

    pub struct AutoreleasePool {
        pool: *mut c_void,
    }

    impl AutoreleasePool {
        pub fn new() -> Self {
            unsafe {
                let cls = objc_getClass(c"NSAutoreleasePool".as_ptr());
                assert!(!cls.is_null(), "NSAutoreleasePool class unavailable");
                let alloc: unsafe extern "C" fn(*mut c_void, *mut c_void) -> *mut c_void =
                    std::mem::transmute(objc_msgSend as *const ());
                let init: unsafe extern "C" fn(*mut c_void, *mut c_void) -> *mut c_void =
                    std::mem::transmute(objc_msgSend as *const ());
                let raw = alloc(cls, sel_registerName(c"alloc".as_ptr()));
                let pool = init(raw, sel_registerName(c"init".as_ptr()));
                assert!(!pool.is_null(), "NSAutoreleasePool init returned null");
                Self { pool }
            }
        }
    }

    impl Drop for AutoreleasePool {
        fn drop(&mut self) {
            if !self.pool.is_null() {
                unsafe {
                    // In non-GC Objective-C, `[pool drain]` drains and releases the pool.
                    let drain: unsafe extern "C" fn(*mut c_void, *mut c_void) =
                        std::mem::transmute(objc_msgSend as *const ());
                    drain(self.pool, sel_registerName(c"drain".as_ptr()));
                }
            }
        }
    }

    unsafe fn view_frame(view: *mut c_void) -> NSRect {
        if view.is_null() {
            return NSRect {
                origin: NSPoint { x: 0.0, y: 0.0 },
                size: NSSize {
                    width: 0.0,
                    height: 0.0,
                },
            };
        }
        #[cfg(target_arch = "aarch64")]
        unsafe {
            let f: unsafe extern "C" fn(*mut c_void, *mut c_void) -> NSRect =
                std::mem::transmute(objc_msgSend as *const ());
            f(view, sel_registerName(c"frame".as_ptr()))
        }
        #[cfg(target_arch = "x86_64")]
        unsafe {
            let mut out = NSRect {
                origin: NSPoint { x: 0.0, y: 0.0 },
                size: NSSize {
                    width: 0.0,
                    height: 0.0,
                },
            };
            let f: unsafe extern "C" fn(*mut NSRect, *mut c_void, *mut c_void) =
                std::mem::transmute(objc_msgSend_stret as *const ());
            f(&mut out, view, sel_registerName(c"frame".as_ptr()));
            out
        }
    }

    pub struct TestParentWindow {
        window: *mut c_void,
        content_view: *mut c_void,
    }

    impl TestParentWindow {
        pub fn create(width: u32, height: u32) -> Option<Self> {
            let _pool = AutoreleasePool::new();
            unsafe {
                let app_cls = objc_getClass(c"NSApplication".as_ptr());
                assert!(!app_cls.is_null(), "NSApplication class unavailable");
                let shared_app: unsafe extern "C" fn(*mut c_void, *mut c_void) -> *mut c_void =
                    std::mem::transmute(objc_msgSend as *const ());
                let _ = shared_app(app_cls, sel_registerName(c"sharedApplication".as_ptr()));

                let win_cls = objc_getClass(c"NSWindow".as_ptr());
                assert!(!win_cls.is_null(), "NSWindow class unavailable");
                let alloc: unsafe extern "C" fn(*mut c_void, *mut c_void) -> *mut c_void =
                    std::mem::transmute(objc_msgSend as *const ());
                let init_window: unsafe extern "C" fn(
                    *mut c_void,
                    *mut c_void,
                    NSRect,
                    usize,
                    usize,
                    i8,
                ) -> *mut c_void = std::mem::transmute(objc_msgSend as *const ());
                let raw = alloc(win_cls, sel_registerName(c"alloc".as_ptr()));
                let window = init_window(
                    raw,
                    sel_registerName(c"initWithContentRect:styleMask:backing:defer:".as_ptr()),
                    NSRect {
                        origin: NSPoint { x: 80.0, y: 80.0 },
                        size: NSSize {
                            width: f64::from(width),
                            height: f64::from(height),
                        },
                    },
                    NS_WINDOW_STYLE_MASK_TITLED
                        | NS_WINDOW_STYLE_MASK_CLOSABLE
                        | NS_WINDOW_STYLE_MASK_RESIZABLE,
                    NS_BACKING_STORE_BUFFERED,
                    0,
                );
                assert!(
                    !window.is_null(),
                    "NSWindow initWithContentRect: returned null"
                );

                // Own the window release explicitly in Drop so close() does not double-free.
                let set_released_when_closed: unsafe extern "C" fn(*mut c_void, *mut c_void, i8) =
                    std::mem::transmute(objc_msgSend as *const ());
                set_released_when_closed(
                    window,
                    sel_registerName(c"setReleasedWhenClosed:".as_ptr()),
                    0,
                );

                let get_content_view: unsafe extern "C" fn(
                    *mut c_void,
                    *mut c_void,
                ) -> *mut c_void = std::mem::transmute(objc_msgSend as *const ());
                let content_view =
                    get_content_view(window, sel_registerName(c"contentView".as_ptr()));
                assert!(
                    !content_view.is_null(),
                    "NSWindow contentView returned null"
                );
                Some(Self {
                    window,
                    content_view,
                })
            }
        }

        pub fn parent_window(&self) -> ParentWindow {
            ParentWindow::Cocoa(self.content_view)
        }

        pub fn pump_events(&self, dur: Duration) {
            let deadline = Instant::now() + dur;
            loop {
                let _pool = AutoreleasePool::new();
                let remaining = deadline.saturating_duration_since(Instant::now());
                unsafe {
                    let _ = CFRunLoopRunInMode(
                        kCFRunLoopDefaultMode,
                        remaining.as_secs_f64().min(0.02),
                        0,
                    );
                }
                if Instant::now() >= deadline {
                    break;
                }
                std::thread::sleep(Duration::from_millis(8));
            }
        }

        pub fn resize(&self, width: u32, height: u32) {
            let _pool = AutoreleasePool::new();
            unsafe {
                let set_content_size: unsafe extern "C" fn(*mut c_void, *mut c_void, NSSize) =
                    std::mem::transmute(objc_msgSend as *const ());
                set_content_size(
                    self.window,
                    sel_registerName(c"setContentSize:".as_ptr()),
                    NSSize {
                        width: f64::from(width),
                        height: f64::from(height),
                    },
                );
            }
        }

        pub fn frame_size(&self) -> (f64, f64) {
            let rect = unsafe { view_frame(self.content_view) };
            (rect.size.width, rect.size.height)
        }

        pub fn view_size(view: *mut c_void) -> (f64, f64) {
            let rect = unsafe { view_frame(view) };
            (rect.size.width, rect.size.height)
        }

        pub fn subviews(&self) -> Vec<*mut c_void> {
            let _pool = AutoreleasePool::new();
            unsafe {
                let get_subviews: unsafe extern "C" fn(*mut c_void, *mut c_void) -> *mut c_void =
                    std::mem::transmute(objc_msgSend as *const ());
                let get_count: unsafe extern "C" fn(*mut c_void, *mut c_void) -> usize =
                    std::mem::transmute(objc_msgSend as *const ());
                let object_at: unsafe extern "C" fn(
                    *mut c_void,
                    *mut c_void,
                    usize,
                ) -> *mut c_void = std::mem::transmute(objc_msgSend as *const ());
                let subviews =
                    get_subviews(self.content_view, sel_registerName(c"subviews".as_ptr()));
                if subviews.is_null() {
                    return Vec::new();
                }
                let count = get_count(subviews, sel_registerName(c"count".as_ptr()));
                let mut out = Vec::with_capacity(count);
                for idx in 0..count {
                    let child =
                        object_at(subviews, sel_registerName(c"objectAtIndex:".as_ptr()), idx);
                    if !child.is_null() {
                        out.push(child);
                    }
                }
                out
            }
        }

        pub fn has_accessible_child(&self) -> bool {
            let _pool = AutoreleasePool::new();
            // Query each bundle's own AppKit view while it is still attached.
            self.subviews().into_iter().any(|view| unsafe {
                let children: unsafe extern "C" fn(*mut c_void, *mut c_void) -> *mut c_void =
                    std::mem::transmute(objc_msgSend as *const ());
                let count: unsafe extern "C" fn(*mut c_void, *mut c_void) -> usize =
                    std::mem::transmute(objc_msgSend as *const ());
                let nodes = children(view, sel_registerName(c"accessibilityChildren".as_ptr()));
                !nodes.is_null() && count(nodes, sel_registerName(c"count".as_ptr())) > 0
            })
        }

        pub fn wait_for_subview(&self, timeout: Duration) -> Option<*mut c_void> {
            let deadline = Instant::now() + timeout;
            loop {
                self.pump_events(Duration::from_millis(16));
                if let Some(&child) = self.subviews().first() {
                    return Some(child);
                }
                if Instant::now() >= deadline {
                    return None;
                }
            }
        }

        pub fn wait_for_parent_and_child_frame(
            &self,
            child: *mut c_void,
            expected_parent: (u32, u32),
            expected_child: (u32, u32),
            tolerance: f64,
            timeout: Duration,
        ) -> ((f64, f64), (f64, f64)) {
            let deadline = Instant::now() + timeout;
            loop {
                self.pump_events(Duration::from_millis(16));
                let _pool = AutoreleasePool::new();
                assert!(
                    self.subviews().contains(&child),
                    "child NSView {child:?} was removed from NSWindow contentView subviews during event pump"
                );
                let parent_sz = self.frame_size();
                let child_sz = Self::view_size(child);
                let parent_matched = (parent_sz.0 - f64::from(expected_parent.0)).abs()
                    <= tolerance
                    && (parent_sz.1 - f64::from(expected_parent.1)).abs() <= tolerance;
                let child_matched = (child_sz.0 - f64::from(expected_child.0)).abs() <= tolerance
                    && (child_sz.1 - f64::from(expected_child.1)).abs() <= tolerance;
                if parent_matched && child_matched {
                    return (parent_sz, child_sz);
                }
                if Instant::now() >= deadline {
                    return (parent_sz, child_sz);
                }
            }
        }

        pub fn wait_for_no_subviews(&self, timeout: Duration) -> bool {
            let deadline = Instant::now() + timeout;
            loop {
                self.pump_events(Duration::from_millis(16));
                if self.subviews().is_empty() {
                    return true;
                }
                if Instant::now() >= deadline {
                    return false;
                }
            }
        }
    }

    impl Drop for TestParentWindow {
        fn drop(&mut self) {
            if !self.window.is_null() {
                let _pool = AutoreleasePool::new();
                unsafe {
                    let close: unsafe extern "C" fn(*mut c_void, *mut c_void) =
                        std::mem::transmute(objc_msgSend as *const ());
                    close(self.window, sel_registerName(c"close".as_ptr()));
                    objc_release(self.window);
                }
            }
        }
    }
}

#[cfg(all(unix, not(target_os = "macos")))]
mod platform {
    use std::ffi::{c_char, c_int, c_long, c_uint, c_ulong, c_void};
    use std::ptr;
    use std::time::{Duration, Instant};

    use gedk_fx_host::ParentWindow;

    type Display = c_void;
    type Window = c_ulong;

    const STRUCTURE_NOTIFY_MASK: c_long = 1 << 17;
    const SUBSTRUCTURE_NOTIFY_MASK: c_long = 1 << 19;

    #[repr(C)]
    struct XEvent {
        pad: [c_long; 24],
    }

    pub struct TestParentWindow {
        _lib: libloading::Library,
        display: *mut Display,
        window: Window,
        resize_fn: unsafe extern "C" fn(*mut Display, Window, c_uint, c_uint) -> c_int,
        flush_fn: unsafe extern "C" fn(*mut Display) -> c_int,
        sync_fn: unsafe extern "C" fn(*mut Display, c_int) -> c_int,
        pending_fn: unsafe extern "C" fn(*mut Display) -> c_int,
        next_event_fn: unsafe extern "C" fn(*mut Display, *mut XEvent) -> c_int,
        query_tree_fn: unsafe extern "C" fn(
            *mut Display,
            Window,
            *mut Window,
            *mut Window,
            *mut *mut Window,
            *mut c_uint,
        ) -> c_int,
        get_geometry_fn: unsafe extern "C" fn(
            *mut Display,
            Window,
            *mut Window,
            *mut c_int,
            *mut c_int,
            *mut c_uint,
            *mut c_uint,
            *mut c_uint,
            *mut c_uint,
        ) -> c_int,
        free_fn: unsafe extern "C" fn(*mut c_void) -> c_int,
        destroy_fn: unsafe extern "C" fn(*mut Display, Window) -> c_int,
        close_fn: unsafe extern "C" fn(*mut Display) -> c_int,
    }

    impl TestParentWindow {
        pub fn create(width: u32, height: u32) -> Option<Self> {
            let display_env = std::env::var_os("DISPLAY");
            if display_env.as_deref().is_none_or(|v| v.is_empty()) {
                return None;
            }
            let display_desc = display_env
                .as_deref()
                .map(|v| v.to_string_lossy().into_owned())
                .unwrap_or_default();

            unsafe {
                let lib = libloading::Library::new("libX11.so.6").unwrap_or_else(|e| {
                    panic!("DISPLAY={display_desc:?} is set, but loading libX11.so.6 failed: {e}")
                });
                let open_display: unsafe extern "C" fn(*const c_char) -> *mut Display = *lib
                    .get(b"XOpenDisplay\0")
                    .expect("missing XOpenDisplay in libX11.so.6");
                let default_screen: unsafe extern "C" fn(*mut Display) -> c_int = *lib
                    .get(b"XDefaultScreen\0")
                    .expect("missing XDefaultScreen in libX11.so.6");
                let root_window: unsafe extern "C" fn(*mut Display, c_int) -> Window = *lib
                    .get(b"XRootWindow\0")
                    .expect("missing XRootWindow in libX11.so.6");
                let create_simple: unsafe extern "C" fn(
                    *mut Display,
                    Window,
                    c_int,
                    c_int,
                    c_uint,
                    c_uint,
                    c_uint,
                    c_ulong,
                    c_ulong,
                ) -> Window = *lib
                    .get(b"XCreateSimpleWindow\0")
                    .expect("missing XCreateSimpleWindow in libX11.so.6");
                let select_input: unsafe extern "C" fn(*mut Display, Window, c_long) -> c_int =
                    *lib.get(b"XSelectInput\0")
                        .expect("missing XSelectInput in libX11.so.6");
                let map_window: unsafe extern "C" fn(*mut Display, Window) -> c_int = *lib
                    .get(b"XMapWindow\0")
                    .expect("missing XMapWindow in libX11.so.6");
                let resize_fn: unsafe extern "C" fn(*mut Display, Window, c_uint, c_uint) -> c_int =
                    *lib.get(b"XResizeWindow\0")
                        .expect("missing XResizeWindow in libX11.so.6");
                let flush_fn: unsafe extern "C" fn(*mut Display) -> c_int =
                    *lib.get(b"XFlush\0").expect("missing XFlush in libX11.so.6");
                let sync_fn: unsafe extern "C" fn(*mut Display, c_int) -> c_int =
                    *lib.get(b"XSync\0").expect("missing XSync in libX11.so.6");
                let pending_fn: unsafe extern "C" fn(*mut Display) -> c_int = *lib
                    .get(b"XPending\0")
                    .expect("missing XPending in libX11.so.6");
                let next_event_fn: unsafe extern "C" fn(*mut Display, *mut XEvent) -> c_int = *lib
                    .get(b"XNextEvent\0")
                    .expect("missing XNextEvent in libX11.so.6");
                let query_tree_fn: unsafe extern "C" fn(
                    *mut Display,
                    Window,
                    *mut Window,
                    *mut Window,
                    *mut *mut Window,
                    *mut c_uint,
                ) -> c_int = *lib
                    .get(b"XQueryTree\0")
                    .expect("missing XQueryTree in libX11.so.6");
                let get_geometry_fn: unsafe extern "C" fn(
                    *mut Display,
                    Window,
                    *mut Window,
                    *mut c_int,
                    *mut c_int,
                    *mut c_uint,
                    *mut c_uint,
                    *mut c_uint,
                    *mut c_uint,
                ) -> c_int = *lib
                    .get(b"XGetGeometry\0")
                    .expect("missing XGetGeometry in libX11.so.6");
                let free_fn: unsafe extern "C" fn(*mut c_void) -> c_int =
                    *lib.get(b"XFree\0").expect("missing XFree in libX11.so.6");
                let destroy_fn: unsafe extern "C" fn(*mut Display, Window) -> c_int = *lib
                    .get(b"XDestroyWindow\0")
                    .expect("missing XDestroyWindow in libX11.so.6");
                let close_fn: unsafe extern "C" fn(*mut Display) -> c_int = *lib
                    .get(b"XCloseDisplay\0")
                    .expect("missing XCloseDisplay in libX11.so.6");

                let display = open_display(ptr::null());
                assert!(
                    !display.is_null(),
                    "DISPLAY={display_desc:?} is set, but XOpenDisplay(NULL) returned null"
                );
                let screen = default_screen(display);
                let root = root_window(display, screen);
                let window = create_simple(display, root, 0, 0, width, height, 0, 0, 0);
                if window == 0 {
                    close_fn(display);
                    panic!(
                        "DISPLAY={display_desc:?} is set, but XCreateSimpleWindow({width}x{height}) returned 0"
                    );
                }
                let _ = select_input(
                    display,
                    window,
                    STRUCTURE_NOTIFY_MASK | SUBSTRUCTURE_NOTIFY_MASK,
                );
                let _ = map_window(display, window);
                let _ = sync_fn(display, 0);

                Some(Self {
                    _lib: lib,
                    display,
                    window,
                    resize_fn,
                    flush_fn,
                    sync_fn,
                    pending_fn,
                    next_event_fn,
                    query_tree_fn,
                    get_geometry_fn,
                    free_fn,
                    destroy_fn,
                    close_fn,
                })
            }
        }

        pub fn parent_window(&self) -> ParentWindow {
            ParentWindow::X11(self.window as u64)
        }

        pub fn drain_events(&self) {
            unsafe {
                let _ = (self.flush_fn)(self.display);
                let mut event = XEvent { pad: [0; 24] };
                while (self.pending_fn)(self.display) > 0 {
                    let _ = (self.next_event_fn)(self.display, &mut event);
                }
            }
        }

        pub fn pump_events(&self, dur: Duration) {
            let deadline = Instant::now() + dur;
            loop {
                self.drain_events();
                if Instant::now() >= deadline {
                    break;
                }
                std::thread::sleep(Duration::from_millis(8));
            }
        }

        pub fn resize(&self, width: u32, height: u32) {
            unsafe {
                let _ = (self.resize_fn)(self.display, self.window, width, height);
                let _ = (self.sync_fn)(self.display, 0);
            }
        }

        pub fn child_windows(&self) -> Vec<Window> {
            unsafe {
                let mut root: Window = 0;
                let mut parent: Window = 0;
                let mut children_ptr: *mut Window = ptr::null_mut();
                let mut count: c_uint = 0;
                let ok = (self.query_tree_fn)(
                    self.display,
                    self.window,
                    &mut root,
                    &mut parent,
                    &mut children_ptr,
                    &mut count,
                );
                let children = if ok != 0 && !children_ptr.is_null() && count > 0 {
                    std::slice::from_raw_parts(children_ptr, count as usize).to_vec()
                } else {
                    Vec::new()
                };
                if !children_ptr.is_null() {
                    let _ = (self.free_fn)(children_ptr as *mut c_void);
                }
                children
            }
        }

        pub fn window_size(&self, w: Window) -> Option<(u32, u32)> {
            unsafe {
                let mut root: Window = 0;
                let mut x: c_int = 0;
                let mut y: c_int = 0;
                let mut width: c_uint = 0;
                let mut height: c_uint = 0;
                let mut border: c_uint = 0;
                let mut depth: c_uint = 0;
                let ok = (self.get_geometry_fn)(
                    self.display,
                    w,
                    &mut root,
                    &mut x,
                    &mut y,
                    &mut width,
                    &mut height,
                    &mut border,
                    &mut depth,
                );
                (ok != 0).then_some((width, height))
            }
        }

        pub fn parent_size(&self) -> (u32, u32) {
            self.window_size(self.window)
                .expect("XGetGeometry failed for X11 parent window")
        }

        pub fn wait_for_child(&self, timeout: Duration) -> Option<Window> {
            let deadline = Instant::now() + timeout;
            loop {
                self.drain_events();
                if let Some(&child) = self.child_windows().first()
                    && let Some((w, h)) = self.window_size(child)
                    && w > 0
                    && h > 0
                {
                    return Some(child);
                }
                if Instant::now() >= deadline {
                    return None;
                }
                std::thread::sleep(Duration::from_millis(8));
            }
        }

        pub fn wait_for_parent_and_child_geometry(
            &self,
            child: Window,
            expected_parent: (u32, u32),
            expected_child: (u32, u32),
            tolerance: i32,
            timeout: Duration,
        ) -> ((u32, u32), Option<(u32, u32)>) {
            let deadline = Instant::now() + timeout;
            loop {
                self.drain_events();
                let parent_sz = self.parent_size();
                let child_sz = self.window_size(child);
                let parent_matched = (parent_sz.0 as i32 - expected_parent.0 as i32).abs()
                    <= tolerance
                    && (parent_sz.1 as i32 - expected_parent.1 as i32).abs() <= tolerance;
                let child_matched = child_sz.is_some_and(|(cw, ch)| {
                    (cw as i32 - expected_child.0 as i32).abs() <= tolerance
                        && (ch as i32 - expected_child.1 as i32).abs() <= tolerance
                });
                if parent_matched && child_matched {
                    return (parent_sz, child_sz);
                }
                if Instant::now() >= deadline {
                    return (parent_sz, child_sz);
                }
                std::thread::sleep(Duration::from_millis(8));
            }
        }

        pub fn wait_for_no_children(&self, previous_child: Window, timeout: Duration) -> bool {
            let deadline = Instant::now() + timeout;
            loop {
                self.drain_events();
                let children = self.child_windows();
                if children.is_empty() && !children.contains(&previous_child) {
                    return true;
                }
                if Instant::now() >= deadline {
                    return false;
                }
                std::thread::sleep(Duration::from_millis(8));
            }
        }
    }

    impl Drop for TestParentWindow {
        fn drop(&mut self) {
            unsafe {
                let _ = (self.destroy_fn)(self.display, self.window);
                let _ = (self.sync_fn)(self.display, 0);
                let _ = (self.close_fn)(self.display);
            }
        }
    }
}

#[cfg(any(target_os = "macos", all(unix, not(target_os = "macos"))))]
fn size_close(actual: (f64, f64), expected: (u32, u32), tol: f64) -> bool {
    (actual.0 - f64::from(expected.0)).abs() <= tol
        && (actual.1 - f64::from(expected.1)).abs() <= tol
}

/// A Rust gedk panel (`examples/gain_panel.panel.rs`) embeds as a child of the host's
/// parent window, at its `DevicePanel::SIZE`, and goes away on detach. Opening it twice checks
/// that the panel host outlives its first editor: gedk's platform exists once per process.
fn rust_panel_editors_attach_and_detach_twice() -> TestOutcome {
    #[cfg(target_os = "macos")]
    let _outer_pool = platform::AutoreleasePool::new();

    let modules = FsModules::new(common::examples_dir());
    let out_dir = tempfile::tempdir().expect("out tempdir");
    let built = build_plugin(
        &build_request("gain_panel.gedk", out_dir.path(), vec![BuildFormat::Clap]),
        &modules,
    )
    .expect("build gain_panel CLAP");
    const PANEL_SIZE: (u32, u32) = (340, 200);

    for format in [BuildFormat::Clap] {
        let artifact = built
            .artifact(format)
            .unwrap_or_else(|| panic!("missing built {format:?} artifact"));
        let api = WindowApi::platform_default();
        let plugin = LoadedPlugin::load(artifact)
            .unwrap_or_else(|e| panic!("load {format:?} gain_panel: {e}"));
        assert!(plugin.has_editor(), "{format:?} gain_panel must report an editor");

        let Some(parent) = platform::TestParentWindow::create(PANEL_SIZE.0, PANEL_SIZE.1) else {
            return TestOutcome::Skipped(format!(
                "no desktop display available for {format:?} parent-window attach"
            ));
        };
        let raw_parent = parent.parent_window();

        for cycle in 1..=2 {
            let mut editor = plugin
                .open_editor(api)
                .unwrap_or_else(|e| panic!("{format:?} cycle {cycle}: open_editor failed: {e}"));
            let size = editor.size().expect("editor size");
            assert_eq!(
                (size.width, size.height),
                PANEL_SIZE,
                "{format:?} the editor opens at the panel's size"
            );
            editor.attach(raw_parent).unwrap_or_else(|e| {
                panic!("{format:?} cycle {cycle}: attach({raw_parent:?}) failed: {e}")
            });
            let _ = editor.show();
            parent.pump_events(Duration::from_millis(200));

            #[cfg(any(windows, all(unix, not(target_os = "macos"))))]
            let child = parent
                .wait_for_child(Duration::from_millis(1500))
                .unwrap_or_else(|| {
                    panic!("{format:?} cycle {cycle}: the Rust panel made no child window")
                });
            #[cfg(target_os = "macos")]
            parent
                .wait_for_subview(Duration::from_millis(1500))
                .unwrap_or_else(|| {
                    panic!("{format:?} cycle {cycle}: the Rust panel added no subview")
                });
            // Let the panel draw a few frames.
            parent.pump_events(Duration::from_millis(200));
            #[cfg(target_os = "macos")]
            assert!(
                parent.has_accessible_child(),
                "{format:?} cycle {cycle}: no accessible editor content"
            );

            editor
                .detach()
                .unwrap_or_else(|e| panic!("{format:?} cycle {cycle}: detach failed: {e}"));
            drop(editor);

            #[cfg(any(windows, all(unix, not(target_os = "macos"))))]
            assert!(
                parent.wait_for_no_children(child, Duration::from_millis(1500)),
                "{format:?} cycle {cycle}: the Rust panel left its child window behind"
            );
            #[cfg(target_os = "macos")]
            assert!(
                parent.wait_for_no_subviews(Duration::from_millis(1500)),
                "{format:?} cycle {cycle}: the Rust panel left its subview behind"
            );
            println!("[{format:?}] Rust panel cycle {cycle} attached and detached");
        }
    }
    TestOutcome::Passed
}

fn parse_harness_action() -> HarnessAction {
    let mut list_only = false;
    let mut ignored_only = false;
    let mut exact = false;
    let mut filters: Vec<String> = Vec::new();
    let mut skips: Vec<String> = Vec::new();

    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--list" => list_only = true,
            "--ignored" => ignored_only = true,
            "--exact" => exact = true,
            "--skip" => {
                if let Some(val) = args.next() {
                    skips.push(val);
                }
            }
            "--format" | "--color" | "--test-threads" | "--logfile" => {
                let _ = args.next();
            }
            s if s.starts_with("--skip=") => {
                skips.push(s.trim_start_matches("--skip=").to_string());
            }
            // Standalone flags (including `--report-time`, `--report-time=...`, `--nocapture`,
            // `--show-output`, etc.) never consume the following positional argument.
            s if s.starts_with('-') => {}
            other => filters.push(other.to_string()),
        }
    }

    let matches = |pat: &str| {
        if exact {
            TEST_NAME == pat
        } else {
            TEST_NAME.contains(pat)
        }
    };
    let selected = !ignored_only
        && (filters.is_empty() || filters.iter().any(|f| matches(f)))
        && !skips.iter().any(|s| matches(s));

    if list_only {
        return HarnessAction::List { selected };
    }
    if selected {
        HarnessAction::Run
    } else {
        HarnessAction::FilteredOut
    }
}

fn main() {
    match parse_harness_action() {
        HarnessAction::List { selected } => {
            if selected {
                println!("{TEST_NAME}: test");
            }
        }
        HarnessAction::FilteredOut => {
            println!(
                "\nrunning 0 tests\n\ntest result: ok. 0 passed; 0 failed; 0 ignored; 0 measured; 1 filtered out"
            );
        }
        HarnessAction::Run => {
            println!("\nrunning 1 test");
            let outcome = rust_panel_editors_attach_and_detach_twice();
            match outcome {
                TestOutcome::Passed => {
                    println!(
                        "test {TEST_NAME} ... ok\n\ntest result: ok. 1 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out"
                    );
                }
                TestOutcome::Skipped(reason) => {
                    println!(
                        "test {TEST_NAME} ... ignored, {reason}\n\ntest result: ok. 0 passed; 0 failed; 1 ignored; 0 measured; 0 filtered out"
                    );
                }
            }
        }
    }
}
