#[cfg(not(all(target_os = "macos", feature = "accessibility")))]
fn main() {}

#[cfg(all(target_os = "macos", feature = "accessibility"))]
mod macos_a11y_test {
    use std::ffi::{CStr, CString, c_char, c_void};

    use gedk_platform::testing::{NotoFont, load_noto_font_bytes};
    use gedk_platform::{
        AccessibilityActionKind, AccessibilityMode, AccessibilityRole, Backend, Event, PlatformApp,
        PlatformConfig, Rect, TextDirection, WindowId,
    };

    type Id = *mut c_void;
    type Sel = *mut c_void;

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

    unsafe fn msg_id_usize(obj: Id, selector: &str, arg: usize) -> Id {
        let f: unsafe extern "C" fn(Id, Sel, usize) -> Id =
            unsafe { std::mem::transmute(objc_msgSend as *const ()) };
        unsafe { f(obj, sel(selector), arg) }
    }

    unsafe fn msg_bool(obj: Id, selector: &str) -> bool {
        let f: unsafe extern "C" fn(Id, Sel) -> i8 =
            unsafe { std::mem::transmute(objc_msgSend as *const ()) };
        unsafe { f(obj, sel(selector)) != 0 }
    }

    unsafe fn msg_responds_to(obj: Id, selector: &str) -> bool {
        let f: unsafe extern "C" fn(Id, Sel, Sel) -> i8 =
            unsafe { std::mem::transmute(objc_msgSend as *const ()) };
        unsafe { f(obj, sel("respondsToSelector:"), sel(selector)) != 0 }
    }

    unsafe fn nsstring_to_rust(nsstr: Id) -> Option<String> {
        if nsstr.is_null() {
            return None;
        }
        let f: unsafe extern "C" fn(Id, Sel) -> *const c_char =
            unsafe { std::mem::transmute(objc_msgSend as *const ()) };
        let ptr = unsafe { f(nsstr, sel("UTF8String")) };
        if ptr.is_null() {
            return None;
        }
        Some(
            unsafe { CStr::from_ptr(ptr) }
                .to_string_lossy()
                .into_owned(),
        )
    }

    struct DiscoveredNode {
        obj: Id,
        role: String,
        title: String,
        label: String,
    }

    unsafe fn collect_ax_subtree(node: Id, out: &mut Vec<DiscoveredNode>, depth: usize) {
        if node.is_null() || depth > 16 {
            return;
        }
        let role = if unsafe { msg_responds_to(node, "accessibilityRole") } {
            unsafe { nsstring_to_rust(msg_id(node, "accessibilityRole")) }.unwrap_or_default()
        } else {
            String::new()
        };
        let title = if unsafe { msg_responds_to(node, "accessibilityTitle") } {
            unsafe { nsstring_to_rust(msg_id(node, "accessibilityTitle")) }.unwrap_or_default()
        } else {
            String::new()
        };
        let label = if unsafe { msg_responds_to(node, "accessibilityLabel") } {
            unsafe { nsstring_to_rust(msg_id(node, "accessibilityLabel")) }.unwrap_or_default()
        } else {
            String::new()
        };
        out.push(DiscoveredNode {
            obj: node,
            role,
            title,
            label,
        });

        if unsafe { msg_responds_to(node, "accessibilityChildren") } {
            let children = unsafe { msg_id(node, "accessibilityChildren") };
            if !children.is_null() {
                let count = unsafe { msg_usize(children, "count") };
                for i in 0..count {
                    let child = unsafe { msg_id_usize(children, "objectAtIndex:", i) };
                    unsafe { collect_ax_subtree(child, out, depth + 1) };
                }
            }
        }
    }

    pub fn macos_live_nsaccessibility_hierarchy_and_axpress_round_trip() {
        let mut app = PlatformApp::new(PlatformConfig {
            backend: Backend::MacOS,
            accessibility_mode: AccessibilityMode::Always,
            title: "macOS NSAccessibility Round-Trip".to_string(),
            width: 640,
            height: 480,
            resizable: true,
            ..Default::default()
        })
        .expect("macOS PlatformApp init with AccessibilityMode::Always");

        assert_eq!(app.active_backend(), Backend::MacOS);
        assert!(app.is_accessibility_supported());

        let mut text_engine = app.text_engine();
        let latin_bytes =
            load_noto_font_bytes(NotoFont::Latin).expect("load Latin system font on macOS");
        let font = text_engine
            .load_font_bytes(&latin_bytes)
            .expect("load font bytes");
        let shaped = text_engine
            .shape_text(
                "Hello macOS",
                font,
                18,
                TextDirection::Ltr,
                Some("en"),
                None,
            )
            .expect("shape text");

        let btn_id = {
            let mut tree = app.accessibility_tree(WindowId::PRIMARY);
            let root = tree.root().expect("primary window a11y root");
            tree.set_name(root, "Main Window").unwrap();
            tree.set_bounds(root, Rect::new(0.0, 0.0, 640.0, 480.0))
                .unwrap();

            let btn = tree
                .create_sub_element(root, AccessibilityRole::Button, None)
                .unwrap();
            tree.set_name(btn, "Press Me").unwrap();
            tree.set_bounds(btn, Rect::new(20.0, 20.0, 140.0, 44.0))
                .unwrap();
            tree.add_action(btn, AccessibilityActionKind::Click)
                .unwrap();

            let field = tree
                .create_sub_element(root, AccessibilityRole::TextField, None)
                .unwrap();
            tree.set_name(field, "Greeting").unwrap();
            tree.set_bounds(field, Rect::new(20.0, 84.0, 240.0, 36.0))
                .unwrap();
            let _te = tree
                .create_text_edit_elements(field, &shaped, 24.0, None, true)
                .unwrap();

            tree.set_focus(btn).unwrap();
            tree.commit().unwrap();
            btn
        };

        // Query NSApplication's live NSWindow -> contentView NSAccessibility hierarchy in-process.
        let mut discovered = Vec::new();
        unsafe {
            let nsapp_cls = objc_getClass(c"NSApplication".as_ptr());
            assert!(!nsapp_cls.is_null(), "NSApplication class must exist");
            let nsapp = msg_id(nsapp_cls, "sharedApplication");
            assert!(!nsapp.is_null(), "sharedApplication must be initialized");
            let windows = msg_id(nsapp, "windows");
            assert!(!windows.is_null(), "NSApp.windows must be non-null");
            let win_count = msg_usize(windows, "count");
            assert!(win_count >= 1, "expected at least one live NSWindow");

            for i in 0..win_count {
                let win = msg_id_usize(windows, "objectAtIndex:", i);
                let content_view = msg_id(win, "contentView");
                if !content_view.is_null() {
                    collect_ax_subtree(content_view, &mut discovered, 0);
                }
            }
        }

        assert!(
            app.is_screen_reader_active(),
            "synchronous NSAccessibility query must activate accesskit_macos adapter"
        );

        let button_node = discovered
        .iter()
        .find(|n| n.role == "AXButton" && (n.title == "Press Me" || n.label == "Press Me"))
        .unwrap_or_else(|| {
            let summary: Vec<String> = discovered
                .iter()
                .map(|n| format!("role={:?} title={:?} label={:?}", n.role, n.title, n.label))
                .collect();
            panic!(
                "expected AXButton 'Press Me' in NSAccessibility hierarchy; discovered: {summary:?}"
            );
        });

        let has_text_field = discovered
            .iter()
            .any(|n| n.role == "AXTextField" && (n.title == "Greeting" || n.label == "Greeting"));
        assert!(
            has_text_field,
            "expected AXTextField 'Greeting' in NSAccessibility hierarchy"
        );

        // Invoke AXPress in-process on the exposed button element.
        let pressed = unsafe {
            assert!(
                msg_responds_to(button_node.obj, "accessibilityPerformPress"),
                "AXButton must respond to accessibilityPerformPress"
            );
            msg_bool(button_node.obj, "accessibilityPerformPress")
        };
        assert!(pressed, "accessibilityPerformPress must return YES");

        // Drain events and verify Event::AccessibilityAction arrives with Click on btn_id!
        let events = app.poll_events().expect("poll_events after AXPress");
        let matched = events.iter().any(|ev| {
            matches!(
                ev,
                Event::AccessibilityAction {
                    window_id,
                    target,
                    action: AccessibilityActionKind::Click,
                    data: None,
                } if *window_id == WindowId::PRIMARY && *target == btn_id
            )
        });
        assert!(
            matched,
            "expected Event::AccessibilityAction(Click) for button {btn_id:?}, got: {events:?}"
        );
    }
}

#[cfg(all(target_os = "macos", feature = "accessibility"))]
fn main() {
    macos_a11y_test::macos_live_nsaccessibility_hierarchy_and_axpress_round_trip();
}
