#[cfg(not(target_os = "macos"))]
fn main() {}

#[cfg(target_os = "macos")]
mod live;

#[cfg(target_os = "macos")]
mod macos_hosted_test {
    use std::ffi::{CString, c_char, c_void};

    use super::live::draw_and_read_back;
    use gedk_platform::{
        AccessibilityMode, Backend, ForeignParent, PlatformApp, PlatformConfig, PlatformError,
        PrimaryWindowMode, Rect, WindowConfig, WindowFlags, WindowId,
    };
    use gedk_renderer::Renderer2D;

    type Id = *mut c_void;
    type Sel = *mut c_void;

    #[repr(C)]
    #[derive(Copy, Clone)]
    struct NSPoint {
        x: f64,
        y: f64,
    }

    #[repr(C)]
    #[derive(Copy, Clone)]
    struct NSSize {
        width: f64,
        height: f64,
    }

    #[repr(C)]
    #[derive(Copy, Clone)]
    struct NSRect {
        origin: NSPoint,
        size: NSSize,
    }

    unsafe extern "C" {
        fn objc_getClass(name: *const c_char) -> Id;
        fn sel_registerName(name: *const c_char) -> Sel;
        fn objc_msgSend();
    }

    unsafe fn sel(name: &str) -> Sel {
        let cstr = CString::new(name).unwrap();
        unsafe { sel_registerName(cstr.as_ptr()) }
    }

    unsafe fn msg_id(obj: Id, selector: &str) -> Id {
        let f: unsafe extern "C" fn(Id, Sel) -> Id =
            unsafe { std::mem::transmute(objc_msgSend as *const ()) };
        unsafe { f(obj, sel(selector)) }
    }

    unsafe fn msg_usize(obj: Id, selector: &str) -> usize {
        let f: unsafe extern "C" fn(Id, Sel) -> usize =
            unsafe { std::mem::transmute(objc_msgSend as *const ()) };
        unsafe { f(obj, sel(selector)) }
    }

    pub fn macos_live_hosted_embedding_into_foreign_nsview() {
        // Boot host NSApplication and create a host-owned NSWindow + container NSView.
        let (host_win, host_view) = unsafe {
            let nsapp_cls = objc_getClass(c"NSApplication".as_ptr());
            let _nsapp = msg_id(nsapp_cls, "sharedApplication");

            let nswin_cls = objc_getClass(c"NSWindow".as_ptr());
            let alloc_win = msg_id(nswin_cls, "alloc");
            let init_fn: unsafe extern "C" fn(Id, Sel, NSRect, usize, usize, i8) -> Id =
                std::mem::transmute(objc_msgSend as *const ());
            let frame = NSRect {
                origin: NSPoint { x: 80.0, y: 80.0 },
                size: NSSize {
                    width: 480.0,
                    height: 320.0,
                },
            };
            let win = init_fn(
                alloc_win,
                sel("initWithContentRect:styleMask:backing:defer:"),
                frame,
                1 | 2 | 4 | 8, // titled | closable | miniaturizable | resizable
                2,             // NSBackingStoreBuffered
                0,
            );
            assert!(!win.is_null(), "failed to allocate host NSWindow");
            let view = msg_id(win, "contentView");
            assert!(
                !view.is_null(),
                "host NSWindow contentView must be non-null"
            );
            (win, view)
        };

        let mut app = PlatformApp::new(PlatformConfig {
            backend: Backend::MacOS,
            accessibility_mode: if cfg!(feature = "accessibility") {
                AccessibilityMode::Auto
            } else {
                AccessibilityMode::Disabled
            },
            title: "macOS Hosted Hidden Primary".to_string(),
            width: 320,
            height: 240,
            resizable: true,
            primary_window_mode: PrimaryWindowMode::Hidden,
            host_pumped: true,
            ..Default::default()
        })
        .expect("PlatformApp::new(MacOS, Hidden, host_pumped=true)");

        assert_eq!(app.active_backend(), Backend::MacOS);
        assert_eq!(app.primary_window_mode(), PrimaryWindowMode::Hidden);
        assert!(app.is_host_pumped());
        assert!(matches!(
            app.make_current(WindowId::PRIMARY),
            Err(PlatformError::InvalidWindow(0))
        ));

        let embedded_id = app
            .create_window(WindowConfig {
                title: "macOS Embedded Editor".to_string(),
                width: 400,
                height: 260,
                foreign_parent: Some(ForeignParent::AppKit(host_view)),
                ..Default::default()
            })
            .expect("embed GodotContentView into host NSView");

        let subview_count = unsafe {
            let subviews = msg_id(host_view, "subviews");
            msg_usize(subviews, "count")
        };
        assert!(
            subview_count >= 1,
            "host NSView must contain the attached embedded child subview"
        );

        // Programmatic resize updates metrics synchronously.
        app.set_window_size(embedded_id, 440, 280)
            .expect("set_window_size on embedded AppKit view");
        assert_eq!(
            app.window_metrics(embedded_id)
                .expect("embedded metrics")
                .logical_size,
            (440, 280)
        );

        // Breakout popup anchored to embedded view.
        let popup_id = app
            .create_window(WindowConfig {
                title: "macOS Embedded Popup".to_string(),
                width: 180,
                height: 90,
                flags: WindowFlags::POPUP | WindowFlags::NO_FOCUS,
                parent: Some(embedded_id),
                anchor: Some(Rect::new(20.0, 20.0, 100.0, 24.0)),
                ..Default::default()
            })
            .expect("create breakout popup anchored to embedded NSView");
        app.destroy_window(popup_id).expect("destroy popup");

        // GL 3.3 Core rendering into embedded child view.
        let mut renderer = Renderer2D::new(&app).expect("Renderer2D::new on macOS");
        draw_and_read_back(
            &mut renderer,
            &mut app,
            embedded_id,
            [0.12, 0.16, 0.24, 1.0],
            "macos embedded",
            |frame| frame.draw_rect(Rect::new(16.0, 16.0, 120.0, 64.0), [0.90, 0.35, 0.20, 1.0]),
        )
        .expect("render into embedded macOS NSView");

        app.destroy_window(embedded_id)
            .expect("detach embedded NSView cleanly");
        let subview_count_after = unsafe {
            let subviews = msg_id(host_view, "subviews");
            msg_usize(subviews, "count")
        };
        assert_eq!(
            subview_count_after, 0,
            "embedded NSView must be removed from host superview on destroy_window"
        );

        // Drop Renderer2D with zero open editors in Hidden mode.
        drop(renderer);
        drop(app);

        unsafe {
            let _ = msg_id(host_win, "close");
        }
    }
}

#[cfg(target_os = "macos")]
fn main() {
    macos_hosted_test::macos_live_hosted_embedding_into_foreign_nsview();
}
