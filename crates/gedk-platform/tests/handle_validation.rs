#![cfg(feature = "accessibility")]

use accesskit::{Action, ActionRequest, NodeId, TreeId};
use gedk_platform::testing::{NotoFont, load_noto_font_bytes};
use gedk_platform::{
    AccessibilityActionKind, AccessibilityElementId, AccessibilityFlag, AccessibilityMode,
    AccessibilityRole, Backend, PlatformApp, PlatformConfig, PlatformError, Rect, TextDirection,
    WindowConfig, WindowFlags, WindowId,
};

#[test]
fn handle_validation_windows_fonts_and_accessibility_elements() {
    let mut app = PlatformApp::new(PlatformConfig {
        backend: Backend::Headless,
        accessibility_mode: AccessibilityMode::Always,
        title: "Handle Validation Primary".to_string(),
        width: 800,
        height: 600,
        resizable: true,
        ..Default::default()
    })
    .expect("init headless Always app");

    let rust_text = app.testing().seam_implementations().text
        == gedk_platform::testing::Implementation::Rust;

    let w2 = app
        .create_window(WindowConfig {
            title: "Secondary".to_string(),
            width: 320,
            height: 240,
            flags: WindowFlags::RESIZABLE,
            parent: None,
            anchor: None,
            ..Default::default()
        })
        .expect("create secondary window");

    let stale_win = app
        .create_window(WindowConfig {
            title: "Transient".to_string(),
            width: 200,
            height: 150,
            flags: WindowFlags::empty(),
            parent: None,
            anchor: None,
            ..Default::default()
        })
        .expect("create transient window");
    app.destroy_window(stale_win)
        .expect("destroy transient window");

    let bogus_win = WindowId(9999);
    for bad_win in [stale_win, bogus_win] {
        let raw = bad_win.raw();
        assert!(matches!(
            app.destroy_window(bad_win),
            Err(PlatformError::InvalidWindow(id)) if id == raw
        ));
        assert!(matches!(
            app.set_window_title(bad_win, "Nope"),
            Err(PlatformError::InvalidWindow(id)) if id == raw
        ));
        assert!(matches!(
            app.physical_size(bad_win),
            Err(PlatformError::InvalidWindow(id)) if id == raw
        ));
        assert!(matches!(
            app.logical_size(bad_win),
            Err(PlatformError::InvalidWindow(id)) if id == raw
        ));
        assert!(matches!(
            app.scale_factor(bad_win),
            Err(PlatformError::InvalidWindow(id)) if id == raw
        ));
        assert!(matches!(
            app.set_ime_active(bad_win, true),
            Err(PlatformError::InvalidWindow(id)) if id == raw
        ));
        assert!(matches!(
            app.set_ime_rect(bad_win, Rect::new(0.0, 0.0, 10.0, 10.0)),
            Err(PlatformError::InvalidWindow(id)) if id == raw
        ));
        assert!(matches!(
            app.set_vsync(bad_win, false),
            Err(PlatformError::InvalidWindow(id)) if id == raw
        ));
        assert!(matches!(
            app.vsync(bad_win),
            Err(PlatformError::InvalidWindow(id)) if id == raw
        ));
        // Non-popup create_window with stale/bogus parent returns InvalidWindow(parent).
        assert!(matches!(
            app.create_window(WindowConfig {
                title: "BadParentNonPopup".to_string(),
                width: 100,
                height: 100,
                flags: WindowFlags::TRANSIENT,
                parent: Some(bad_win),
                anchor: None,
                ..Default::default()
            }),
            Err(PlatformError::InvalidWindow(id)) if id == raw
        ));
        // Popup create_window with stale/bogus parent preserves InvalidWindowConfig.
        assert!(matches!(
            app.create_window(WindowConfig {
                title: "BadParentPopup".to_string(),
                width: 100,
                height: 100,
                flags: WindowFlags::POPUP,
                parent: Some(bad_win),
                anchor: Some(Rect::new(0.0, 0.0, 20.0, 20.0)),
                ..Default::default()
            }),
            Err(PlatformError::InvalidWindowConfig(_))
        ));
        // Headless make_current / swap_buffers preserve HeadlessNoFramebuffer before window checks.
        assert!(matches!(
            app.make_current(bad_win),
            Err(PlatformError::HeadlessNoFramebuffer)
        ));
        assert!(matches!(
            app.swap_buffers(bad_win),
            Err(PlatformError::HeadlessNoFramebuffer)
        ));

        // Fallible window-scoped accessibility calls return InvalidWindow(exact id).
        {
            let mut bad_tree = app.accessibility_tree(bad_win);
            assert!(matches!(
                bad_tree.root(),
                Err(PlatformError::InvalidWindow(id)) if id == raw
            ));
            assert!(matches!(
                bad_tree.create_element(AccessibilityRole::Button),
                Err(PlatformError::InvalidWindow(id)) if id == raw
            ));
            assert!(matches!(
                bad_tree.set_name(AccessibilityElementId(1), "Nope"),
                Err(PlatformError::InvalidWindow(id)) if id == raw
            ));
            assert!(matches!(
                bad_tree.commit(),
                Err(PlatformError::InvalidWindow(id)) if id == raw
            ));
        }

        // Window-scoped test hooks return InvalidWindow(exact id) and free injected requests cleanly.
        {
            let mut testing = app.testing();
            assert!(matches!(
                testing.set_headless_scale_factor(bad_win, 2.0),
                Err(PlatformError::InvalidWindow(id)) if id == raw
            ));
            assert!(matches!(
                testing.headless_window_state(bad_win),
                Err(PlatformError::InvalidWindow(id)) if id == raw
            ));
            assert!(matches!(
                testing.simulate_accessibility_deactivation(bad_win),
                Err(PlatformError::InvalidWindow(id)) if id == raw
            ));
            assert!(matches!(
                testing.simulate_accessibility_activation(bad_win),
                Err(PlatformError::InvalidWindow(id)) if id == raw
            ));
            assert!(matches!(
                testing.take_simulated_adapter_update(bad_win),
                Err(PlatformError::InvalidWindow(id)) if id == raw
            ));
            let req = ActionRequest {
                action: Action::Click,
                target_tree: TreeId::ROOT,
                target_node: NodeId(1),
                data: None,
            };
            assert!(matches!(
                testing.inject_accessibility_action_request(bad_win, req, false),
                Err(PlatformError::InvalidWindow(id)) if id == raw
            ));
            assert!(matches!(
                testing.wayland_dispatch_key_to_popup(bad_win, 65, 'a'),
                Err(PlatformError::InvalidWindow(id)) if id == raw
            ));
            assert!(matches!(
                testing.wayland_set_window_suspended(bad_win, true),
                Err(PlatformError::InvalidWindow(id)) if id == raw
            ));
            assert!(matches!(
                testing.wayland_completed_frame_gen(bad_win),
                Err(PlatformError::InvalidWindow(id)) if id == raw
            ));
            assert!(matches!(
                testing.wayland_arm_frame_wait(bad_win, 1),
                Err(PlatformError::InvalidWindow(id)) if id == raw
            ));
            assert!(matches!(
                testing.wayland_deliver_frame_gen(bad_win, 1),
                Err(PlatformError::InvalidWindow(id)) if id == raw
            ));
            assert!(matches!(
                testing.wayland_is_frame_wait_pending(bad_win),
                Err(PlatformError::InvalidWindow(id)) if id == raw
            ));
        }
    }

    // Wayland-only test hooks on a valid Headless window return InvalidArgument.
    {
        let mut testing = app.testing();
        assert!(matches!(
            testing.wayland_emulate_vsync_active(),
            Err(PlatformError::InvalidArgument(_))
        ));
        assert!(matches!(
            testing.wayland_dispatch_key_to_popup(WindowId::PRIMARY, 65, 'a'),
            Err(PlatformError::InvalidArgument(_))
        ));
        assert!(matches!(
            testing.wayland_set_window_suspended(WindowId::PRIMARY, true),
            Err(PlatformError::InvalidArgument(_))
        ));
        assert!(matches!(
            testing.wayland_completed_frame_gen(WindowId::PRIMARY),
            Err(PlatformError::InvalidArgument(_))
        ));
        assert!(matches!(
            testing.wayland_arm_frame_wait(WindowId::PRIMARY, 1),
            Err(PlatformError::InvalidArgument(_))
        ));
        assert!(matches!(
            testing.wayland_deliver_frame_gen(WindowId::PRIMARY, 1),
            Err(PlatformError::InvalidArgument(_))
        ));
        assert!(matches!(
            testing.wayland_is_frame_wait_pending(WindowId::PRIMARY),
            Err(PlatformError::InvalidArgument(_))
        ));
    }

    // Freed FontId returns InvalidFont carrying the exact FontId.
    let mut text = app.text_engine();
    let latin_bytes = load_noto_font_bytes(NotoFont::Latin).expect("read latin font");
    let valid_font = text.load_font_bytes(&latin_bytes).expect("load latin font");
    let freed_font = text.load_font_bytes(&latin_bytes).expect("load temp font");
    assert!(text.is_font_valid(valid_font));
    assert!(text.is_font_valid(freed_font));
    text.free_font(freed_font).expect("free temp font");
    assert!(text.is_font_valid(valid_font));
    assert!(!text.is_font_valid(freed_font));

    assert!(matches!(
        text.free_font(freed_font),
        Err(PlatformError::InvalidFont(id)) if id == freed_font
    ));
    assert!(matches!(
        text.shape_text("hi", freed_font, 16, TextDirection::Ltr, Some("en"), None),
        Err(PlatformError::InvalidFont(id)) if id == freed_font
    ));
    assert!(matches!(
        text.rasterize_glyph(freed_font, 16, 1),
        Err(PlatformError::InvalidFont(id)) if id == freed_font
    ));
    let mut shaped_for_add = text
        .create_shaped_text(TextDirection::Ltr)
        .expect("create shaped text");
    assert!(matches!(
        shaped_for_add.add_string("hi", freed_font, 16, Some("en"), None),
        Err(PlatformError::InvalidFont(id)) if id == freed_font
    ));

    // Create elements in PRIMARY and w2, then verify stale + cross-window rejection.
    let shaped_line = text
        .shape_text(
            "Hello world",
            valid_font,
            20,
            TextDirection::Ltr,
            Some("en"),
            None,
        )
        .expect("shape line");

    let (w2_root, w2_btn) = {
        let mut t2 = app.accessibility_tree(w2);
        let r = t2.root().expect("w2 root");
        let b = t2
            .create_sub_element(r, AccessibilityRole::Button, None)
            .expect("w2 button");
        t2.set_name(b, "W2 Button").expect("w2 set_name");
        t2.commit().expect("w2 commit");
        (r, b)
    };

    let mut t1 = app.accessibility_tree(WindowId::PRIMARY);
    let p_root = t1.root().expect("primary root");
    let container = t1
        .create_sub_element(p_root, AccessibilityRole::Container, None)
        .expect("create container");
    let child_a = t1
        .create_sub_element(container, AccessibilityRole::Button, None)
        .expect("create child_a");
    let child_b = t1
        .create_sub_element(container, AccessibilityRole::Button, None)
        .expect("create child_b");

    // Outbound Unknown action is rejected with InvalidArgument.
    assert!(matches!(
        t1.add_action(child_a, AccessibilityActionKind::Unknown(19)),
        Err(PlatformError::InvalidArgument(_))
    ));

    // Cross-window element mutation is rejected with InvalidAccessibilityElement(exact id).
    assert!(matches!(
        t1.set_name(w2_btn, "CrossWindow"),
        Err(PlatformError::InvalidAccessibilityElement(id)) if id == w2_btn
    ));
    assert!(matches!(
        t1.set_role(w2_btn, AccessibilityRole::StaticText),
        Err(PlatformError::InvalidAccessibilityElement(id)) if id == w2_btn
    ));
    assert!(matches!(
        t1.set_flag(w2_btn, AccessibilityFlag::Disabled, true),
        Err(PlatformError::InvalidAccessibilityElement(id)) if id == w2_btn
    ));
    assert!(matches!(
        t1.create_sub_element(w2_root, AccessibilityRole::Button, None),
        Err(PlatformError::InvalidAccessibilityElement(id)) if id == w2_root
    ));
    assert!(matches!(
        t1.free_element(w2_btn),
        Err(PlatformError::InvalidAccessibilityElement(id)) if id == w2_btn
    ));

    // Stale element & freed subtree descendant rejection.
    let subtree_root = t1
        .create_sub_element(p_root, AccessibilityRole::Container, None)
        .expect("subtree root");
    let subtree_child = t1
        .create_sub_element(subtree_root, AccessibilityRole::Button, None)
        .expect("subtree child");
    t1.free_element(subtree_root).expect("free subtree root");

    let bogus_elem = AccessibilityElementId(0xBEEF_CAFE);
    for stale in [subtree_root, subtree_child, bogus_elem] {
        assert!(matches!(
            t1.set_name(stale, "Stale"),
            Err(PlatformError::InvalidAccessibilityElement(id)) if id == stale
        ));
        assert!(matches!(
            t1.free_element(stale),
            Err(PlatformError::InvalidAccessibilityElement(id)) if id == stale
        ));
    }

    // set_children rejects stale or cross-window child with exact offending child ID and zero partial mutation.
    t1.commit().expect("commit before invalid set_children");
    assert!(matches!(
        t1.set_children(container, &[child_a, w2_btn]),
        Err(PlatformError::InvalidAccessibilityElement(id)) if id == w2_btn
    ));
    assert!(matches!(
        t1.set_children(container, &[child_a, subtree_child]),
        Err(PlatformError::InvalidAccessibilityElement(id)) if id == subtree_child
    ));
    t1.commit().expect("commit after rejected set_children");
    t1.inspect_consumer_tree(|tree| {
        let state = tree.state();
        let node = state
            .node_by_tree_local_id(container.to_accesskit_node_id(), TreeId::ROOT)
            .expect("container node");
        let kids: Vec<u64> = node.children().map(|c| c.locate().0.0).collect();
        assert_eq!(kids, vec![child_a.raw(), child_b.raw()]);
    })
    .expect("inspect consumer tree");

    // set_text_selection rejects non-line elements, lines belonging to another text field,
    // and an ordinary element with a genuine text run reparented under it via set_children.
    let tf1 = t1
        .create_sub_element(p_root, AccessibilityRole::TextField, None)
        .expect("tf1");
    let te1 = t1
        .create_text_edit_elements(tf1, &shaped_line, 24.0, None, true)
        .expect("te1");
    let tf2 = t1
        .create_sub_element(p_root, AccessibilityRole::TextField, None)
        .expect("tf2");
    let te2 = t1
        .create_text_edit_elements(tf2, &shaped_line, 24.0, None, true)
        .expect("te2");

    // Set a valid selection on tf1 first so we can verify rejected calls don't partially mutate it.
    t1.set_text_selection(tf1, te1.line_id, 0, te1.line_id, 5)
        .expect("valid selection on tf1");

    // Same-window non-line element rejected with exact ID.
    assert!(matches!(
        t1.set_text_selection(tf1, child_a, 0, te1.line_id, 5),
        Err(PlatformError::InvalidAccessibilityElement(id)) if id == child_a
    ));
    // Line belonging to another text field (tf2) rejected with exact ID.
    assert!(matches!(
        t1.set_text_selection(tf1, te1.line_id, 0, te2.line_id, 5),
        Err(PlatformError::InvalidAccessibilityElement(id)) if id == te2.line_id
    ));
    // Cross-window target rejected with exact ID.
    assert!(matches!(
        t1.set_text_selection(w2_btn, te1.line_id, 0, te1.line_id, 5),
        Err(PlatformError::InvalidAccessibilityElement(id)) if id == w2_btn
    ));

    // Contrived S9 check: reparent a genuine text run from te2 under an ordinary container child of tf1.
    let fake_line = t1
        .create_sub_element(tf1, AccessibilityRole::Container, None)
        .expect("fake line container");
    assert!(!te2.run_ids.is_empty());
    t1.set_children(te2.line_id, &[])
        .expect("detach runs from te2 before reparenting");
    t1.set_children(fake_line, &te2.run_ids)
        .expect("reparent genuine text run under ordinary container");
    assert!(matches!(
        t1.set_text_selection(tf1, fake_line, 0, fake_line, 2),
        Err(PlatformError::InvalidAccessibilityElement(id)) if id == fake_line
    ));

    t1.commit().expect("final commit");
    t1.inspect_consumer_tree(|tree| {
        let state = tree.state();
        let node = state
            .node_by_tree_local_id(tf1.to_accesskit_node_id(), TreeId::ROOT)
            .expect("tf1 node");
        assert!(
            node.text_selection().is_some(),
            "prior valid selection on tf1 must remain intact after rejected selection updates"
        );
    })
    .expect("inspect tf1 selection");

    if rust_text {
        let prior = t1
            .inspect_consumer_tree(|tree| {
                tree.state()
                    .node_by_tree_local_id(tf1.to_accesskit_node_id(), TreeId::ROOT)
                    .unwrap()
                    .data()
                    .text_selection()
                    .copied()
            })
            .unwrap();
        assert!(
            matches!(t1.set_text_selection(tf1, te1.line_id, 0, w2_btn, 5), Err(PlatformError::InvalidAccessibilityElement(id)) if id == w2_btn)
        );
        t1.commit().unwrap();
        t1.inspect_consumer_tree(|tree| {
            assert_eq!(
                tree.state()
                    .node_by_tree_local_id(tf1.to_accesskit_node_id(), TreeId::ROOT)
                    .unwrap()
                    .data()
                    .text_selection()
                    .copied(),
                prior
            )
        })
        .unwrap();

        t1.free_element(te1.line_id).unwrap();
        t1.commit().unwrap();
        t1.inspect_consumer_tree(|tree| {
            assert!(
                tree.state()
                    .node_by_tree_local_id(tf1.to_accesskit_node_id(), TreeId::ROOT)
                    .unwrap()
                    .data()
                    .text_selection()
                    .is_none()
            )
        })
        .unwrap();
        let fresh = t1
            .create_text_edit_elements(tf1, &shaped_line, 24., None, true)
            .unwrap();
        t1.set_text_selection(tf1, fresh.line_id, 0, fresh.line_id, 5)
            .unwrap();
        t1.commit().unwrap();
        t1.free_element(fresh.run_ids[0]).unwrap();
        t1.commit().unwrap();
        t1.inspect_consumer_tree(|tree| {
            assert!(
                tree.state()
                    .node_by_tree_local_id(tf1.to_accesskit_node_id(), TreeId::ROOT)
                    .unwrap()
                    .data()
                    .text_selection()
                    .is_none()
            )
        })
        .unwrap();

        let outer = t1
            .create_sub_element(p_root, AccessibilityRole::Container, None)
            .unwrap();
        let field = t1
            .create_sub_element(outer, AccessibilityRole::TextField, None)
            .unwrap();
        let nested = t1
            .create_text_edit_elements(field, &shaped_line, 24., None, true)
            .unwrap();
        t1.set_text_selection(field, nested.line_id, 0, nested.line_id, 5)
            .unwrap();
        t1.commit().unwrap();
        t1.free_element(outer).unwrap();
        t1.commit().unwrap();
        assert!(matches!(
            t1.set_name(nested.run_ids[0], "stale"),
            Err(PlatformError::InvalidAccessibilityElement(id)) if id == nested.run_ids[0]
        ));
        let w3 = app
            .create_window(WindowConfig {
                title: "text metadata lifetime".into(),
                ..Default::default()
            })
            .unwrap();
        let run = {
            let mut tree = app.accessibility_tree(w3);
            let root = tree.root().unwrap();
            let field = tree
                .create_sub_element(root, AccessibilityRole::TextField, None)
                .unwrap();
            let line = tree
                .create_text_edit_elements(field, &shaped_line, 24., None, true)
                .unwrap();
            tree.commit().unwrap();
            line.run_ids[0]
        };
        app.destroy_window(w3).unwrap();
        assert!(matches!(
            app.accessibility_tree(w3).set_name(run, "destroyed"),
            Err(PlatformError::InvalidWindow(id)) if id == w3.raw()
        ));
        assert!(
            app.accessibility_tree(WindowId::PRIMARY)
                .set_name(te2.run_ids[0], "still-live")
                .is_ok(),
            "other windows retain their accessibility elements"
        );
    }

    drop(shaped_for_add);
    drop(shaped_line);
    drop(app);
    assert!(
        !text.is_font_valid(valid_font),
        "fonts must report invalid after PlatformApp shuts down"
    );
}
