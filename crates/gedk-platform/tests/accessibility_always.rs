use accesskit::{
    Action, ActionData, ActionRequest, NodeId, Role, TextDirection as AkDir, TextPosition,
    TextSelection, Toggled, TreeId,
};
use accesskit_consumer::{NodeRef, TreeState};
use gedk_platform::testing::{NotoFont, load_noto_font_bytes};
use gedk_platform::{
    AccessibilityActionData, AccessibilityActionKind, AccessibilityElementId, AccessibilityFlag,
    AccessibilityMode, AccessibilityRole, Backend, Event, PlatformApp, PlatformConfig,
    PlatformError, Rect, TextDirection, WindowId,
};

fn approx_eq(a: f64, b: f64, eps: f64) -> bool {
    (a - b).abs() <= eps
}

fn node_by<'a>(state: &'a TreeState, id: AccessibilityElementId) -> NodeRef<'a> {
    state
        .node_by_tree_local_id(NodeId(id.raw()), TreeId::ROOT)
        .unwrap_or_else(|| panic!("missing accessibility node {:?}", id))
}

#[test]
fn accessibility_always_tree_reactivation_scaling_bidi_text_and_actions() {
    let mut app = PlatformApp::new(PlatformConfig {
        backend: Backend::Headless,
        accessibility_mode: AccessibilityMode::Always,
        title: "A11y Always Comprehensive Test".to_string(),
        width: 800,
        height: 600,
        resizable: true,
        ..Default::default()
    })
    .expect("init headless with Always accessibility");

    assert!(app.is_accessibility_supported());

    let mut text_engine = app.text_engine();
    let latin_font = text_engine
        .load_font_bytes(&load_noto_font_bytes(NotoFont::Latin).expect("read latin font"))
        .expect("load latin font");
    let arabic_font = text_engine
        .load_font_bytes(&load_noto_font_bytes(NotoFont::Arabic).expect("read arabic font"))
        .expect("load arabic font");

    // -------------------------------------------------------------------------
    // 1. Authoritative tree + full & incremental updates validated by accesskit_consumer::Tree
    // -------------------------------------------------------------------------
    let (root, btn, slider, tf_bidi, bidi_te, tf_lig, tf_comb, tf_hard, tf_wrap) = {
        let mut tree = app.accessibility_tree(WindowId::PRIMARY);
        let root = tree.root().expect("root");
        tree.set_name(root, "Main Window").unwrap();
        tree.set_bounds(root, Rect::new(0.0, 0.0, 800.0, 600.0))
            .unwrap();

        let btn = tree
            .create_sub_element(root, AccessibilityRole::Button, None)
            .unwrap();
        tree.set_name(btn, "Play").unwrap();
        tree.set_description(btn, "Start playback").unwrap();
        tree.set_tooltip(btn, "Press Space to play").unwrap();
        tree.set_bounds(btn, Rect::new(20.0, 30.0, 120.0, 40.0))
            .unwrap();
        tree.set_flag(btn, AccessibilityFlag::Disabled, false)
            .unwrap();
        tree.add_action(btn, AccessibilityActionKind::Click)
            .unwrap();
        tree.set_focus(btn).unwrap();

        let slider = tree
            .create_sub_element(root, AccessibilityRole::Slider, None)
            .unwrap();
        tree.set_name(slider, "Volume").unwrap();
        tree.set_bounds(slider, Rect::new(20.0, 90.0, 200.0, 24.0))
            .unwrap();
        tree.set_numeric_range(slider, 0.0, 100.0).unwrap();
        tree.set_numeric_step(slider, 5.0).unwrap();
        tree.set_numeric_value(slider, 40.0).unwrap();
        tree.add_action(slider, AccessibilityActionKind::Increment)
            .unwrap();
        tree.add_action(slider, AccessibilityActionKind::Decrement)
            .unwrap();
        tree.add_action(slider, AccessibilityActionKind::SetValue)
            .unwrap();

        // Mixed LTR + RTL BiDi text field
        let tf_bidi = tree
            .create_sub_element(root, AccessibilityRole::TextField, None)
            .unwrap();
        tree.set_name(tf_bidi, "BiDi Field").unwrap();
        tree.set_bounds(tf_bidi, Rect::new(20.0, 140.0, 400.0, 40.0))
            .unwrap();
        let mut shaped_bidi = text_engine.create_shaped_text(TextDirection::Auto).unwrap();
        shaped_bidi
            .add_string("Hello ", latin_font, 20, Some("en"), None)
            .unwrap();
        shaped_bidi
            .add_string("مرحبا", arabic_font, 20, Some("ar"), None)
            .unwrap();
        shaped_bidi
            .add_string(" world", latin_font, 20, Some("en"), None)
            .unwrap();
        shaped_bidi.shape().unwrap();
        let bidi_te = tree
            .create_text_edit_elements(tf_bidi, &shaped_bidi, 28.0, None, true)
            .unwrap();
        // Forward selection across LTR -> RTL boundary (logical chars 2..11)
        tree.set_text_selection(tf_bidi, bidi_te.line_id, 2, bidi_te.line_id, 11)
            .unwrap();

        // Ligatures text field ("fi fl")
        let tf_lig = tree
            .create_sub_element(root, AccessibilityRole::TextField, None)
            .unwrap();
        tree.set_name(tf_lig, "Ligature Field").unwrap();
        tree.set_bounds(tf_lig, Rect::new(20.0, 200.0, 300.0, 40.0))
            .unwrap();
        let shaped_lig = text_engine
            .shape_text(
                "fi fl",
                latin_font,
                22,
                TextDirection::Ltr,
                Some("en"),
                Some("liga=1"),
            )
            .unwrap();
        let _lig_te = tree
            .create_text_edit_elements(tf_lig, &shaped_lig, 28.0, None, true)
            .unwrap();

        // Combining marks text field ("Cafe\u{0301}")
        let tf_comb = tree
            .create_sub_element(root, AccessibilityRole::TextField, None)
            .unwrap();
        tree.set_name(tf_comb, "Combining Field").unwrap();
        tree.set_bounds(tf_comb, Rect::new(20.0, 260.0, 300.0, 40.0))
            .unwrap();
        let shaped_comb = text_engine
            .shape_text(
                "Cafe\u{0301}",
                latin_font,
                22,
                TextDirection::Ltr,
                Some("en"),
                None,
            )
            .unwrap();
        let _comb_te = tree
            .create_text_edit_elements(tf_comb, &shaped_comb, 28.0, None, true)
            .unwrap();

        // Hard break multi-line text field ("Line1\nLine2")
        let tf_hard = tree
            .create_sub_element(root, AccessibilityRole::MultilineTextField, None)
            .unwrap();
        tree.set_name(tf_hard, "HardBreak Field").unwrap();
        tree.set_bounds(tf_hard, Rect::new(20.0, 320.0, 300.0, 80.0))
            .unwrap();
        let shaped_hard = text_engine
            .shape_text(
                "Line1\nLine2",
                latin_font,
                20,
                TextDirection::Ltr,
                Some("en"),
                None,
            )
            .unwrap();
        let hard_lines = shaped_hard.wrap_lines(0.0).unwrap();
        assert_eq!(hard_lines.len(), 2, "expected 2 hard-break lines");
        for (idx, line) in hard_lines.iter().enumerate() {
            let is_last = idx + 1 == hard_lines.len();
            tree.create_text_edit_elements(tf_hard, line, 24.0, None, is_last)
                .unwrap();
        }

        // Soft-wrap INSIDE a single long word
        let tf_wrap = tree
            .create_sub_element(root, AccessibilityRole::MultilineTextField, None)
            .unwrap();
        tree.set_name(tf_wrap, "MidWordWrap Field").unwrap();
        tree.set_bounds(tf_wrap, Rect::new(20.0, 420.0, 120.0, 100.0))
            .unwrap();
        let shaped_long = text_engine
            .shape_text(
                "supercalifragilisticexpialidocious",
                latin_font,
                20,
                TextDirection::Ltr,
                Some("en"),
                None,
            )
            .unwrap();
        let long_lines = shaped_long.wrap_lines(100.0).unwrap();
        assert!(
            long_lines.len() >= 2,
            "expected single long word to soft-wrap into >=2 lines, got {}",
            long_lines.len()
        );
        for (idx, line) in long_lines.iter().enumerate() {
            let is_last = idx + 1 == long_lines.len();
            tree.create_text_edit_elements(tf_wrap, line, 24.0, None, is_last)
                .unwrap();
        }

        tree.commit().unwrap();
        (
            root, btn, slider, tf_bidi, bidi_te, tf_lig, tf_comb, tf_hard, tf_wrap,
        )
    };

    // Inspect consumer tree after initial commit
    let (btn_bounds_1x, bidi_run0_bounds_1x, bidi_run0_pos_1x) = {
        let tree = app.accessibility_tree(WindowId::PRIMARY);
        tree.inspect_consumer_tree(|ctree| {
            let state = ctree.state();
            assert_eq!(state.root().locate().0, NodeId(root.raw()));
            assert_eq!(
                state.focus().map(|n| n.locate().0),
                Some(NodeId(btn.raw()))
            );

            let btn_node = node_by(state, btn);
            assert_eq!(btn_node.role(), Role::Button);
            assert_eq!(btn_node.data().label(), Some("Play"));
            assert_eq!(btn_node.data().description(), Some("Start playback"));
            assert_eq!(btn_node.data().tooltip(), Some("Press Space to play"));
            let b_rect = btn_node.data().bounds().expect("btn bounds");
            assert!(approx_eq(b_rect.x0, 20.0, 0.01));
            assert!(approx_eq(b_rect.y0, 30.0, 0.01));
            assert!(approx_eq(b_rect.x1, 140.0, 0.01));
            assert!(approx_eq(b_rect.y1, 70.0, 0.01));

            let slider_node = node_by(state, slider);
            assert_eq!(slider_node.role(), Role::Slider);
            assert_eq!(slider_node.numeric_value(), Some(40.0));
            assert_eq!(slider_node.min_numeric_value(), Some(0.0));
            assert_eq!(slider_node.max_numeric_value(), Some(100.0));
            assert_eq!(slider_node.numeric_value_step(), Some(5.0));

            // ---- Verify BiDi runs: logical child order, visual bounds, RTL direction-relative positions, word_starts ----
            assert_eq!(
                bidi_te.run_ids.len(),
                3,
                "expected 3 BiDi runs (Hello , مرحبا,  world)"
            );
            let line_node = node_by(state, bidi_te.line_id);
            let child_ids: Vec<NodeId> = line_node
                .children()
                .map(|c| c.locate().0)
                .collect();
            assert_eq!(
                child_ids,
                bidi_te
                    .run_ids
                    .iter()
                    .map(|id| NodeId(id.raw()))
                    .collect::<Vec<_>>()
            );

            let r0 = node_by(state, bidi_te.run_ids[0]);
            let r1 = node_by(state, bidi_te.run_ids[1]);
            let r2 = node_by(state, bidi_te.run_ids[2]);
            assert_eq!(r0.role(), Role::TextRun);
            assert_eq!(r0.data().value(), Some("Hello "));
            assert_eq!(r0.data().text_direction(), Some(AkDir::LeftToRight));
            assert_eq!(r1.data().value(), Some("مرحبا"));
            assert_eq!(r1.data().text_direction(), Some(AkDir::RightToLeft));
            assert_eq!(r2.data().value(), Some(" world"));
            assert_eq!(r2.data().text_direction(), Some(AkDir::LeftToRight));

            // RTL character_positions must be non-decreasing from right edge leftward!
            let r1_pos = r1.data().character_positions().expect("rtl char positions");
            let r1_w = r1.data().character_widths().expect("rtl char widths");
            let r1_lens = r1.data().character_lengths();
            assert_eq!(r1_lens.len(), 5, "مرحبا has 5 grapheme clusters");
            assert_eq!(r1_pos.len(), 5);
            assert_eq!(r1_w.len(), 5);
            for i in 1..r1_pos.len() {
                assert!(
                    r1_pos[i] >= r1_pos[i - 1] - 0.01,
                    "RTL character_positions must advance monotonically from right edge leftward: {:?}",
                    r1_pos
                );
            }
            assert!(
                r1_pos[0] >= -0.5 && r1_pos[0] < 2.0,
                "first logical RTL character should start near right edge (pos ~0), got {:?}",
                r1_pos
            );

            // Selection on tf_bidi spans run 0 -> run 1
            let tf_node = node_by(state, tf_bidi);
            let sel = tf_node
                .data()
                .text_selection()
                .expect("bidi text_selection");
            assert_eq!(sel.anchor.node, NodeId(bidi_te.run_ids[0].raw()));
            assert_eq!(sel.anchor.character_index, 2);
            assert_eq!(sel.focus.node, NodeId(bidi_te.run_ids[1].raw()));
            assert_eq!(sel.focus.character_index, 5);

            // ---- Verify ligature subdivision ("fi fl") ----
            let lig_tf = node_by(state, tf_lig);
            let lig_line = lig_tf.children().next().unwrap();
            let lig_run = lig_line.children().next().unwrap();
            assert_eq!(lig_run.data().value(), Some("fi fl"));
            let lig_lens = lig_run.data().character_lengths();
            assert_eq!(
                lig_lens,
                &[1, 1, 1, 1, 1],
                "fi/fl ligatures must subdivide into 5 grapheme clusters"
            );
            let lig_w = lig_run.data().character_widths().unwrap();
            assert!(
                lig_w.iter().all(|&w| w > 0.0),
                "subdivided ligature chars must have positive widths: {:?}",
                lig_w
            );

            // ---- Verify combining marks ("Cafe\u{0301}") ----
            let comb_tf = node_by(state, tf_comb);
            let comb_line = comb_tf.children().next().unwrap();
            let comb_run = comb_line.children().next().unwrap();
            assert_eq!(comb_run.data().value(), Some("Cafe\u{0301}"));
            let comb_lens = comb_run.data().character_lengths();
            assert_eq!(
                comb_lens,
                &[1, 1, 1, 3],
                "e + U+0301 must be emitted as a single 3-byte grapheme cluster"
            );

            // ---- Verify hard breaks ("Line1\nLine2") ----
            let hard_tf = node_by(state, tf_hard);
            let hard_lines: Vec<NodeRef<'_>> = hard_tf.children().collect();
            assert_eq!(hard_lines.len(), 2);
            let h_run0 = hard_lines[0].children().next().unwrap();
            assert_eq!(
                h_run0.data().value(),
                Some("Line1\n"),
                "hard break must preserve explicit trailing newline"
            );
            let h_run1 = hard_lines[1].children().next().unwrap();
            assert_eq!(h_run1.data().value(), Some("Line2"));

            // ---- Verify soft-wrap INSIDE a single word ----
            let wrap_tf = node_by(state, tf_wrap);
            let wrap_lines: Vec<NodeRef<'_>> = wrap_tf.children().collect();
            assert!(wrap_lines.len() >= 2);
            let w_run0 = wrap_lines[0].children().next().unwrap();
            let w_run0_text = w_run0.data().value().unwrap();
            assert!(
                !w_run0_text.ends_with('\n'),
                "soft-wrapped line must not fabricate a newline"
            );
            let w_run0_widths = w_run0.data().character_widths().unwrap();
            assert!(
                *w_run0_widths.last().unwrap() > 2.0,
                "soft-wrapped line's final character width must not be clobbered to 1px: {:?}",
                w_run0_widths
            );
            let w_run0_words = w_run0.data().word_starts();
            assert!(
                w_run0_words.contains(&0),
                "first line of long word should have genuine word start 0: {:?}",
                w_run0_words
            );

            let w_run1 = wrap_lines[1].children().next().unwrap();
            let w_run1_words = w_run1.data().word_starts();
            assert!(
                !w_run1_words.contains(&0),
                "mid-word soft-wrap continuation line MUST NOT have false word_start 0: {:?}",
                w_run1_words
            );

            (
                b_rect,
                r0.data().bounds().expect("run 0 bounds"),
                r0.data().character_positions().unwrap().to_vec(),
            )
        })
        .expect("consumer tree must exist in Always mode")
    };

    // -------------------------------------------------------------------------
    // 2. Incremental mutation preserves previously set properties + backward selection
    // -------------------------------------------------------------------------
    {
        let mut tree = app.accessibility_tree(WindowId::PRIMARY);
        tree.set_name(btn, "Pause").unwrap();
        // Backward selection (anchor > focus)
        tree.set_text_selection(tf_bidi, bidi_te.line_id, 10, bidi_te.line_id, 3)
            .unwrap();
        tree.commit().unwrap();
        tree.inspect_consumer_tree(|ctree| {
            let state = ctree.state();
            let btn_node = node_by(state, btn);
            assert_eq!(btn_node.data().label(), Some("Pause"));
            // Description, tooltip, bounds MUST still be intact!
            assert_eq!(btn_node.data().description(), Some("Start playback"));
            assert_eq!(btn_node.data().tooltip(), Some("Press Space to play"));
            assert!(btn_node.data().bounds().is_some());

            let tf_node = node_by(state, tf_bidi);
            let sel = tf_node.data().text_selection().unwrap();
            assert_eq!(sel.anchor.node, NodeId(bidi_te.run_ids[1].raw()));
            assert_eq!(sel.anchor.character_index, 4);
            assert_eq!(sel.focus.node, NodeId(bidi_te.run_ids[0].raw()));
            assert_eq!(sel.focus.character_index, 3);
        })
        .unwrap();
    }

    // -------------------------------------------------------------------------
    // 3. Deactivation -> offline edit -> reactivation publishes COMPLETE tree
    //    AND idle activation flushes automatically during poll_events()!
    // -------------------------------------------------------------------------
    app.testing()
        .simulate_accessibility_deactivation(WindowId::PRIMARY)
        .unwrap();
    {
        let mut tree = app.accessibility_tree(WindowId::PRIMARY);
        tree.set_name(btn, "Resume Offline").unwrap();
        tree.commit().unwrap();
    }
    // Reactivate while app is idle (no further commit() call — poll_events() must flush!)
    app.testing()
        .simulate_accessibility_activation(WindowId::PRIMARY)
        .unwrap();
    let _ = app.poll_events().unwrap();
    let full_update = app
        .testing()
        .take_simulated_adapter_update(WindowId::PRIMARY)
        .unwrap()
        .expect("idle poll_events() after activation must produce full TreeUpdate");
    assert!(
        full_update.tree.is_some(),
        "reactivated adapter MUST receive full TreeUpdate with tree_info"
    );
    assert!(
        full_update.nodes.iter().any(|(id, node)| {
            *id == NodeId(btn.raw()) && node.label() == Some("Resume Offline")
        }),
        "full TreeUpdate after reactivation must include offline-edited button node"
    );

    // -------------------------------------------------------------------------
    // 4. Scale-only change (1.0x -> 1.5x -> 2.0x) with ZERO widget edits
    // -------------------------------------------------------------------------
    app.testing()
        .set_headless_scale_factor(WindowId::PRIMARY, 1.5)
        .unwrap();
    let scale_events = app.poll_events().unwrap();
    assert!(
        scale_events.iter().any(|e| matches!(
            e,
            Event::WindowScaleChanged { window_id, scale_factor, .. }
            if *window_id == WindowId::PRIMARY && (*scale_factor - 1.5).abs() < 1e-3
        )),
        "expected WindowScaleChanged(1.5), got {scale_events:?}"
    );
    {
        let mut tree = app.accessibility_tree(WindowId::PRIMARY);
        // Zero widget edits before commit!
        tree.commit().unwrap();
        tree.inspect_consumer_tree(|ctree| {
            let state = ctree.state();
            let b_15 = node_by(state, btn).data().bounds().unwrap();
            assert!(approx_eq(b_15.x0, btn_bounds_1x.x0 * 1.5, 0.05));
            assert!(approx_eq(b_15.y0, btn_bounds_1x.y0 * 1.5, 0.05));
            assert!(approx_eq(b_15.x1, btn_bounds_1x.x1 * 1.5, 0.05));
            assert!(approx_eq(b_15.y1, btn_bounds_1x.y1 * 1.5, 0.05));

            let r0 = node_by(state, bidi_te.run_ids[0]);
            let r0_b_15 = r0.data().bounds().unwrap();
            assert!(approx_eq(
                r0_b_15.x1 - r0_b_15.x0,
                (bidi_run0_bounds_1x.x1 - bidi_run0_bounds_1x.x0) * 1.5,
                0.2
            ));
            let r0_p_15 = r0.data().character_positions().unwrap();
            assert!(approx_eq(
                r0_p_15[3] as f64,
                bidi_run0_pos_1x[3] as f64 * 1.5,
                0.2
            ));
        })
        .unwrap();
    }

    // Scale again to 2.0x — must be 2.0x of original 1.0x (NEVER double-scaled 3.0x!)
    app.testing()
        .set_headless_scale_factor(WindowId::PRIMARY, 2.0)
        .unwrap();
    let _ = app.poll_events().unwrap();
    {
        let mut tree = app.accessibility_tree(WindowId::PRIMARY);
        tree.commit().unwrap();
        tree.inspect_consumer_tree(|ctree| {
            let state = ctree.state();
            let b_20 = node_by(state, btn).data().bounds().unwrap();
            assert!(approx_eq(b_20.x0, btn_bounds_1x.x0 * 2.0, 0.05));
            assert!(approx_eq(b_20.x1, btn_bounds_1x.x1 * 2.0, 0.05));
        })
        .unwrap();
    }

    // -------------------------------------------------------------------------
    // 5. Offline ActionRequest injection (Click, SetValue string/numeric, SetTextSelection, closed-state free)
    // -------------------------------------------------------------------------
    app.testing()
        .inject_accessibility_action_request(
            WindowId::PRIMARY,
            ActionRequest {
                action: Action::Click,
                target_tree: TreeId::ROOT,
                target_node: NodeId(btn.raw()),
                data: None,
            },
            false,
        )
        .unwrap();

    app.testing()
        .inject_accessibility_action_request(
            WindowId::PRIMARY,
            ActionRequest {
                action: Action::SetValue,
                target_tree: TreeId::ROOT,
                target_node: NodeId(tf_bidi.raw()),
                data: Some(ActionData::Value("Deep copied UTF-8 مرحبا".into())),
            },
            false,
        )
        .unwrap();

    app.testing()
        .inject_accessibility_action_request(
            WindowId::PRIMARY,
            ActionRequest {
                action: Action::SetValue,
                target_tree: TreeId::ROOT,
                target_node: NodeId(slider.raw()),
                data: Some(ActionData::NumericValue(75.5)),
            },
            false,
        )
        .unwrap();

    app.testing()
        .inject_accessibility_action_request(
            WindowId::PRIMARY,
            ActionRequest {
                action: Action::SetTextSelection,
                target_tree: TreeId::ROOT,
                target_node: NodeId(tf_bidi.raw()),
                data: Some(ActionData::SetTextSelection(TextSelection {
                    anchor: TextPosition {
                        node: NodeId(bidi_te.run_ids[0].raw()),
                        character_index: 1,
                    },
                    focus: TextPosition {
                        node: NodeId(bidi_te.run_ids[1].raw()),
                        character_index: 3,
                    },
                })),
            },
            false,
        )
        .unwrap();

    // Closed-state injection MUST cleanly free the request and NOT enqueue an event!
    app.testing()
        .inject_accessibility_action_request(
            WindowId::PRIMARY,
            ActionRequest {
                action: Action::SetValue,
                target_tree: TreeId::ROOT,
                target_node: NodeId(tf_bidi.raw()),
                data: Some(ActionData::Value("Must be dropped and freed".into())),
            },
            true,
        )
        .unwrap();

    let action_events = app.poll_events().unwrap();
    let a11y_events: Vec<&Event> = action_events
        .iter()
        .filter(|e| matches!(e, Event::AccessibilityAction { .. }))
        .collect();
    assert_eq!(
        a11y_events.len(),
        4,
        "expected exactly 4 open actions (closed one must be dropped), got {a11y_events:?}"
    );

    assert!(matches!(
        a11y_events[0],
        Event::AccessibilityAction {
            target,
            action: AccessibilityActionKind::Click,
            data: None,
            ..
        } if *target == btn
    ));
    assert!(matches!(
        a11y_events[1],
        Event::AccessibilityAction {
            target,
            action: AccessibilityActionKind::SetValue,
            data: Some(AccessibilityActionData::Value(s)),
            ..
        } if *target == tf_bidi && s == "Deep copied UTF-8 مرحبا"
    ));
    assert!(matches!(
        a11y_events[2],
        Event::AccessibilityAction {
            target,
            action: AccessibilityActionKind::SetValue,
            data: Some(AccessibilityActionData::NumericValue(v)),
            ..
        } if *target == slider && (*v - 75.5).abs() < 1e-6
    ));
    assert!(matches!(
        a11y_events[3],
        Event::AccessibilityAction {
            target,
            action: AccessibilityActionKind::SetTextSelection,
            data: Some(AccessibilityActionData::SetTextSelection {
                anchor_line,
                anchor_offset: 1,
                focus_line,
                focus_offset: 9,
            }),
            ..
        } if *target == tf_bidi && *anchor_line == bidi_te.line_id && *focus_line == bidi_te.line_id
    ));

    // -------------------------------------------------------------------------
    // 6. Consumer-tree verification of every remaining AccessibilityTree setter:
    //    create_element, set_children (attach/reorder/replace), set_role, set_value,
    //    set_transform (1.0x and scaled DPI), set_checked (true/false), clear_actions,
    //    set_flag (true -> false), and free_element (subtree invalidation + parent removal).
    // -------------------------------------------------------------------------
    app.testing()
        .set_headless_scale_factor(WindowId::PRIMARY, 1.0)
        .unwrap();
    let _ = app.poll_events().unwrap();

    let (holder, detached_a, detached_b, free_parent, free_child) = {
        let mut tree = app.accessibility_tree(WindowId::PRIMARY);
        let holder = tree
            .create_sub_element(root, AccessibilityRole::Container, None)
            .unwrap();
        let detached_a = tree.create_element(AccessibilityRole::Button).unwrap();
        let detached_b = tree.create_element(AccessibilityRole::CheckBox).unwrap();
        tree.set_children(holder, &[detached_a, detached_b])
            .unwrap();

        // set_role, set_value, set_transform (1.0x), set_checked(true), add_action, set_flag(true)
        tree.set_role(detached_a, AccessibilityRole::TextField)
            .unwrap();
        tree.set_value(detached_a, "initial value").unwrap();
        tree.set_transform(detached_a, [1.0, 0.0, 0.0, 1.0, 15.0, 25.0])
            .unwrap();
        tree.add_action(detached_a, AccessibilityActionKind::Click)
            .unwrap();
        tree.add_action(detached_a, AccessibilityActionKind::Focus)
            .unwrap();
        tree.set_flag(detached_a, AccessibilityFlag::Disabled, true)
            .unwrap();
        tree.set_flag(detached_a, AccessibilityFlag::ReadOnly, true)
            .unwrap();

        tree.set_checked(detached_b, true).unwrap();

        let free_parent = tree
            .create_sub_element(holder, AccessibilityRole::Panel, None)
            .unwrap();
        let free_child = tree
            .create_sub_element(free_parent, AccessibilityRole::Button, None)
            .unwrap();
        tree.set_name(free_child, "Ephemeral Child").unwrap();

        tree.commit().unwrap();
        tree.inspect_consumer_tree(|ctree| {
            let state = ctree.state();
            let holder_node = node_by(state, holder);
            let kids: Vec<NodeId> = holder_node.children().map(|c| c.locate().0).collect();
            assert_eq!(
                kids,
                vec![
                    NodeId(detached_a.raw()),
                    NodeId(detached_b.raw()),
                    NodeId(free_parent.raw())
                ]
            );

            let na = node_by(state, detached_a);
            assert_eq!(na.role(), Role::TextInput);
            assert_eq!(na.data().value(), Some("initial value"));
            let xform_1x = na
                .data()
                .transform()
                .expect("transform at 1.0x")
                .as_coeffs();
            assert!(approx_eq(xform_1x[0], 1.0, 1e-4));
            assert!(approx_eq(xform_1x[3], 1.0, 1e-4));
            assert!(approx_eq(xform_1x[4], 15.0, 1e-3));
            assert!(approx_eq(xform_1x[5], 25.0, 1e-3));
            assert!(na.data().supports_action(Action::Click));
            assert!(na.data().supports_action(Action::Focus));
            assert!(na.data().is_disabled());
            assert!(na.data().is_read_only());

            let nb = node_by(state, detached_b);
            assert_eq!(nb.role(), Role::CheckBox);
            assert_eq!(nb.data().toggled(), Some(Toggled::True));

            assert!(
                state
                    .node_by_tree_local_id(NodeId(free_child.raw()), TreeId::ROOT)
                    .is_some()
            );
        })
        .unwrap();

        (holder, detached_a, detached_b, free_parent, free_child)
    };

    // Scale to 2.0x and verify set_transform translation scales cleanly to (30.0, 50.0).
    app.testing()
        .set_headless_scale_factor(WindowId::PRIMARY, 2.0)
        .unwrap();
    let _ = app.poll_events().unwrap();
    {
        let mut tree = app.accessibility_tree(WindowId::PRIMARY);
        tree.commit().unwrap();
        tree.inspect_consumer_tree(|ctree| {
            let state = ctree.state();
            let na = node_by(state, detached_a);
            let xform_2x = na
                .data()
                .transform()
                .expect("transform at 2.0x")
                .as_coeffs();
            assert!(approx_eq(xform_2x[0], 1.0, 1e-4));
            assert!(approx_eq(xform_2x[3], 1.0, 1e-4));
            assert!(approx_eq(xform_2x[4], 30.0, 1e-3));
            assert!(approx_eq(xform_2x[5], 50.0, 1e-3));
        })
        .unwrap();
    }

    // Exercise mutations: reorder via set_children, toggle set_flag back to false,
    // toggle set_checked to false, clear_actions, update set_value, and free_element subtree.
    {
        let mut tree = app.accessibility_tree(WindowId::PRIMARY);
        tree.free_element(free_parent).unwrap();
        // Both freed parent and its freed descendant must fail with InvalidAccessibilityElement.
        assert!(matches!(
            tree.set_name(free_parent, "Dead"),
            Err(PlatformError::InvalidAccessibilityElement(id)) if id == free_parent
        ));
        assert!(matches!(
            tree.set_name(free_child, "DeadChild"),
            Err(PlatformError::InvalidAccessibilityElement(id)) if id == free_child
        ));

        // Reorder children: [detached_b, detached_a]
        tree.set_children(holder, &[detached_b, detached_a])
            .unwrap();
        tree.set_value(detached_a, "updated value").unwrap();
        tree.clear_actions(detached_a).unwrap();
        tree.set_flag(detached_a, AccessibilityFlag::Disabled, false)
            .unwrap();
        tree.set_flag(detached_a, AccessibilityFlag::ReadOnly, false)
            .unwrap();
        tree.set_checked(detached_b, false).unwrap();

        tree.commit().unwrap();
        tree.inspect_consumer_tree(|ctree| {
            let state = ctree.state();
            let holder_node = node_by(state, holder);
            let kids: Vec<NodeId> = holder_node.children().map(|c| c.locate().0).collect();
            assert_eq!(
                kids,
                vec![NodeId(detached_b.raw()), NodeId(detached_a.raw())]
            );
            assert!(
                state
                    .node_by_tree_local_id(NodeId(free_parent.raw()), TreeId::ROOT)
                    .is_none()
            );
            assert!(
                state
                    .node_by_tree_local_id(NodeId(free_child.raw()), TreeId::ROOT)
                    .is_none()
            );

            let na = node_by(state, detached_a);
            assert_eq!(na.data().value(), Some("updated value"));
            assert!(!na.data().supports_action(Action::Click));
            assert!(!na.data().supports_action(Action::Focus));
            assert!(!na.data().is_disabled());
            assert!(!na.data().is_read_only());

            let nb = node_by(state, detached_b);
            assert_eq!(nb.data().toggled(), Some(Toggled::False));
        })
        .unwrap();

        // Replace children list with a strict subset: [detached_b], then free detached_a cleanly.
        tree.set_children(holder, &[detached_b]).unwrap();
        tree.commit().unwrap();
        tree.inspect_consumer_tree(|ctree| {
            let state = ctree.state();
            let holder_node = node_by(state, holder);
            let kids: Vec<NodeId> = holder_node.children().map(|c| c.locate().0).collect();
            assert_eq!(kids, vec![NodeId(detached_b.raw())]);
        })
        .unwrap();
        tree.free_element(detached_a).unwrap();
    }
}
