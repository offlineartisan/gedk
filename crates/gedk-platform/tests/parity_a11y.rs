#[allow(dead_code)]
mod parity;
use accesskit::{Action, ActionRequest, Node, NodeId, TreeId, TreeUpdate};
use gedk_platform::testing::{NotoFont, default_seam_implementations, load_noto_font_bytes};
use gedk_platform::*;
use parity::{Capture, Channel, Plan, Session, Tolerances};
use serde_json::json;
use std::collections::{BTreeMap, HashMap};
use std::time::Duration;
const SCENARIO: &str = "a11y_cpp_rust_parity";
fn plan() -> Plan {
    Plan::new(default_seam_implementations(Backend::Headless, true)).unwrap()
}
fn paths(update: &TreeUpdate) -> HashMap<NodeId, String> {
    let nodes: HashMap<_, _> = update.nodes.iter().map(|(id, n)| (*id, n)).collect();
    fn walk(
        id: NodeId,
        path: String,
        nodes: &HashMap<NodeId, &Node>,
        out: &mut HashMap<NodeId, String>,
    ) {
        out.insert(id, path.clone());
        let mut counts = HashMap::new();
        for child in nodes[&id].children() {
            let role = format!("{:?}", nodes[child].role());
            let index = counts.entry(role.clone()).or_insert(0);
            walk(*child, parity::node_path(&path, &role, *index), nodes, out);
            *index += 1;
        }
    }
    let mut result = HashMap::new();
    walk(
        update.tree.as_ref().unwrap().root,
        "window/root".into(),
        &nodes,
        &mut result,
    );
    result
}
fn record_update(
    c: &mut Capture,
    prefix: &str,
    update: &TreeUpdate,
    paths: &HashMap<NodeId, String>,
) {
    c.record(
        format!("{prefix}/contract"),
        Channel::Exact,
        json!([update.tree.is_some(), paths[&update.focus]]),
    );
    let nodes: BTreeMap<_, _> = update
        .nodes
        .iter()
        .map(|(id, node)| (&paths[id], node))
        .collect();
    for (path, node) in nodes {
        let reference = |id: NodeId| paths.get(&id).cloned().expect("structural node identity");
        c.record(format!("{prefix}/{path}/properties"),Channel::Exact,json!({
            "role":format!("{:?}",node.role()),"label":node.label(),"description":node.description(),"tooltip":node.tooltip(),"value":node.value(),
            "children":node.children().iter().map(|id| reference(*id)).collect::<Vec<_>>(),
            "labelled_by":node.labelled_by().iter().map(|id| reference(*id)).collect::<Vec<_>>(),
            "selected":node.is_selected(),"expanded":node.is_expanded(),"hidden":node.is_hidden(),"disabled":node.is_disabled(),
            "toggled":format!("{:?}",node.toggled()),"active_descendant":node.active_descendant().map(reference),
            "actions":([Action::Click,Action::Focus,Action::ScrollIntoView,Action::SetValue].map(|a| node.supports_action(a))),
            "text":[format!("{:?}",node.text_direction()),format!("{:?}",node.character_lengths()),format!("{:?}",node.word_starts())],
            "font":[node.font_family(),node.language()],
            "selection":node.text_selection().map(|s| json!([reference(s.anchor.node),s.anchor.character_index,reference(s.focus.node),s.focus.character_index])),
            "previous":node.previous_on_line().map(reference),"next":node.next_on_line().map(reference)
        }));
        let geometry = json!({
            "bounds":node.bounds().map(|r| [r.x0,r.y0,r.x1,r.y1]),"transform":node.transform().map(|t| t.as_coeffs()),
            "positions":node.character_positions(),"widths":node.character_widths(),"font_size":node.font_size(),"weight":node.font_weight(),
            "numeric_value":node.numeric_value(),"numeric_min":node.min_numeric_value(),"numeric_max":node.max_numeric_value(),"numeric_step":node.numeric_value_step()
        });
        let geometry: serde_json::Map<_, _> = geometry
            .as_object()
            .unwrap()
            .iter()
            .filter(|(_, value)| {
                !value.is_null() && !value.as_array().is_some_and(|v| v.is_empty())
            })
            .map(|(k, v)| (k.clone(), v.clone()))
            .collect();
        if !geometry.is_empty() {
            c.record(
                format!("{prefix}/{path}/geometry"),
                Channel::Geometry,
                json!(geometry),
            );
        }
    }
}
fn capture() -> Capture {
    let mut app = PlatformApp::new(PlatformConfig {
        backend: Backend::Headless,
        accessibility_mode: AccessibilityMode::Always,
        ..Default::default()
    })
    .unwrap();
    let mut c = Capture::new(
        SCENARIO,
        app.testing().seam_implementations().into(),
        "tree;layout;activate;incremental;clean;reactivate;actions;free-v1",
    );
    let mut text = app.text_engine();
    let latin = text
        .load_font_bytes(&load_noto_font_bytes(NotoFont::Latin).unwrap())
        .unwrap();
    let arabic = text
        .load_font_bytes(&load_noto_font_bytes(NotoFont::Arabic).unwrap())
        .unwrap();
    let (button, field, line, run) = {
        let mut tree = app.accessibility_tree(WindowId::PRIMARY);
        let root = tree.root().unwrap();
        tree.set_name(root, "Parity Window").unwrap();
        tree.set_bounds(root, Rect::new(0., 0., 800., 600.))
            .unwrap();
        let button = tree
            .create_sub_element(root, AccessibilityRole::Button, None)
            .unwrap();
        tree.set_name(button, "Play").unwrap();
        tree.set_description(button, "Start playback").unwrap();
        tree.set_tooltip(button, "Space").unwrap();
        tree.set_checked(button, true).unwrap();
        tree.set_selected(button, false).unwrap();
        tree.set_expanded(button, true).unwrap();
        tree.set_bounds(button, Rect::new(4., 5., 60., 20.))
            .unwrap();
        tree.set_transform(button, [1., 0., 0., 1., 2., 3.])
            .unwrap();
        tree.add_action(button, AccessibilityActionKind::Click)
            .unwrap();
        tree.set_focus(button).unwrap();
        let field = tree
            .create_sub_element(root, AccessibilityRole::TextField, None)
            .unwrap();
        tree.set_name(field, "BiDi").unwrap();
        tree.set_labelled_by(field, &[button]).unwrap();
        let mut shaped = text.create_shaped_text(TextDirection::Auto).unwrap();
        shaped
            .add_string("Hello ", latin, 20, Some("en"), None)
            .unwrap();
        shaped
            .add_string("مرحبا", arabic, 20, Some("ar"), None)
            .unwrap();
        shaped
            .add_string(" world", latin, 20, Some("en"), None)
            .unwrap();
        shaped.shape().unwrap();
        let elements = tree
            .create_text_edit_elements(field, &shaped, 28., None, true)
            .unwrap();
        tree.set_text_selection(field, elements.line_id, 2, elements.line_id, 11)
            .unwrap();
        for (name, input, wrap) in [
            ("combining", "Cafe\u{301} fi fl".to_owned(), 0.),
            ("hard", "one\ntwo".into(), 0.),
            ("soft", "supercalifragilisticexpialidocious".into(), 65.),
            ("long", "x".repeat(600), 0.),
            ("long_words", "hello world ".repeat(60), 0.),
        ] {
            let field = tree
                .create_sub_element(root, AccessibilityRole::MultilineTextField, None)
                .unwrap();
            tree.set_name(field, name).unwrap();
            let shaped = text
                .shape_text(
                    &input,
                    latin,
                    20,
                    TextDirection::Ltr,
                    Some("en"),
                    Some("liga=1"),
                )
                .unwrap();
            let lines = shaped.wrap_lines(wrap).unwrap();
            for (i, line) in lines.iter().enumerate() {
                tree.create_text_edit_elements(field, line, 24., None, i + 1 == lines.len())
                    .unwrap();
            }
        }
        tree.commit().unwrap();
        (button, field, elements.line_id, elements.run_ids[0])
    };
    app.testing()
        .simulate_accessibility_activation(WindowId::PRIMARY)
        .unwrap();
    let full = app
        .testing()
        .take_simulated_adapter_update(WindowId::PRIMARY)
        .unwrap()
        .unwrap();
    let node_paths = paths(&full);
    record_update(&mut c, "activation", &full, &node_paths);
    assert!(
        app.testing()
            .take_simulated_adapter_update(WindowId::PRIMARY)
            .unwrap()
            .is_none()
    );
    {
        let mut tree = app.accessibility_tree(WindowId::PRIMARY);
        tree.set_name(button, "Pause").unwrap();
        tree.set_value(field, "").unwrap();
        tree.commit().unwrap();
        c.record(
            "consumer",
            Channel::Exact,
            json!(
                tree.inspect_consumer_tree(|tree| tree
                    .state()
                    .node_by_tree_local_id(NodeId(button.0), TreeId::ROOT)
                    .unwrap()
                    .label())
                    .unwrap()
            ),
        );
    }
    let update = app
        .testing()
        .take_simulated_adapter_update(WindowId::PRIMARY)
        .unwrap()
        .unwrap();
    record_update(&mut c, "incremental", &update, &node_paths);
    c.record(
        "clean",
        Channel::Exact,
        json!(
            app.testing()
                .take_simulated_adapter_update(WindowId::PRIMARY)
                .unwrap()
                .is_none()
        ),
    );
    app.testing()
        .simulate_accessibility_deactivation(WindowId::PRIMARY)
        .unwrap();
    app.testing()
        .simulate_accessibility_activation(WindowId::PRIMARY)
        .unwrap();
    let update = app
        .testing()
        .take_simulated_adapter_update(WindowId::PRIMARY)
        .unwrap()
        .unwrap();
    record_update(&mut c, "reactivation", &update, &node_paths);
    app.testing()
        .inject_accessibility_action_request(
            WindowId::PRIMARY,
            ActionRequest {
                action: Action::Click,
                target_tree: TreeId::ROOT,
                target_node: NodeId(button.0),
                data: None,
            },
            false,
        )
        .unwrap();
    app.wait_events(None).unwrap();
    let events = app.poll_events().unwrap();
    c.record(
        "action",
        Channel::Exact,
        json!(
            events
                .iter()
                .map(|e| match e {
                    Event::AccessibilityAction {
                        target,
                        action,
                        data,
                        ..
                    } => json!([
                        node_paths[&NodeId(target.0)],
                        format!("{action:?}"),
                        format!("{data:?}")
                    ]),
                    _ => panic!("unexpected event {e:?}"),
                })
                .collect::<Vec<_>>()
        ),
    );
    {
        let mut tree = app.accessibility_tree(WindowId::PRIMARY);
        tree.free_element(line).unwrap();
        assert!(matches!(
            tree.set_name(run, "stale"),
            Err(PlatformError::InvalidAccessibilityElement(_))
        ));
        tree.commit().unwrap();
    }
    c.record("freed-subtree", Channel::Exact, json!(true));
    c
}
#[test]
fn a11y_cpp_rust_parity() {
    if parity::is_child(SCENARIO) {
        capture().write(&parity::child_dir()).unwrap();
        return;
    }
    let mut session = Session::new(SCENARIO);
    let first = session
        .run(SCENARIO, &plan(), Duration::from_secs(60))
        .unwrap();
    let second = session
        .run(SCENARIO, &plan(), Duration::from_secs(60))
        .unwrap();
    parity::verdict(
        &parity::compare(&first, &second, &Tolerances::default()).unwrap(),
        &[],
    )
    .unwrap();
    session.finish();
}
