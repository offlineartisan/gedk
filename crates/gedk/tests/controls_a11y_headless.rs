//! End-to-end headless AccessKit consumer-tree verification for the everyday controls:
//! `text_area`, `progress_indicator`, `.tooltip()`, `menu_button`/`menu`, `select`, and `dialog`.
//!
//! One `PlatformApp` per test binary, so this file exercises all six controls sequentially
//! inside a single window and asserts on the live `accesskit_consumer::Tree` serialized through
//! `AccessibilityServerAccessKit`.

use gedk::platform::{
    AccessibilityMode, Backend, Event, Modifiers, PlatformApp, PlatformConfig, WindowId, accesskit,
    key_name_to_keycode,
};
use gedk::prelude::*;

struct ControlsHarness {
    notes: Entity<TextInputState>,
    selected_idx: Option<usize>,
    check_enabled: bool,
    dialog_open: bool,
    tip_focus: FocusHandle,
    select_focus: FocusHandle,
    menu_focus: FocusHandle,
    dialog_opener: FocusHandle,
}

impl Render for ControlsHarness {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let dialog_open = self.dialog_open;
        let check_enabled = self.check_enabled;
        let selected_idx = self.selected_idx;

        let entity = cx.entity().clone();
        let entity_close = cx.entity().clone();

        div()
            .size_full()
            .flex()
            .flex_col()
            .gap(px(8.0))
            .p(px(12.0))
            .child(text_area(&self.notes).w(px(300.0)).h(px(80.0)))
            .child(
                progress_indicator("upload-progress")
                    .label("Upload progress")
                    .value(0.6),
            )
            .child(
                progress_indicator("sync-progress")
                    .label("Syncing")
                    .indeterminate(),
            )
            .child(div().id("save-status").a11y_live(true).child("Saved"))
            .child(
                button("help-btn", "Help")
                    .track_focus(&self.tip_focus)
                    .tooltip("Opens keyboard shortcut reference"),
            )
            .child(
                select("theme-select", selected_idx)
                    .label("Theme")
                    .track_focus(&self.select_focus)
                    .option(SelectOption::new("light", "Light"))
                    .option(SelectOption::new("dark", "Dark"))
                    .on_change(move |idx, _window, cx| {
                        entity.update(cx, |this, cx| {
                            this.selected_idx = Some(idx);
                            cx.notify();
                        });
                    }),
            )
            .child(
                menu_button("actions-btn", "Actions")
                    .track_focus(&self.menu_focus)
                    .item(MenuItem::action("Cut", |_w, _cx| {}).shortcut("Ctrl+X"))
                    .item(MenuItem::separator())
                    .item(MenuItem::checkbox(
                        "Word Wrap",
                        check_enabled,
                        |_v, _w, _cx| {},
                    )),
            )
            .child(
                button("open-dialog-btn", "Delete item")
                    .track_focus(&self.dialog_opener)
                    .on_click(cx.listener(|this, _ev, _window, cx| {
                        this.dialog_open = true;
                        cx.notify();
                    })),
            )
            .child(
                dialog("confirm-delete", dialog_open)
                    .title("Delete item?")
                    .description("This cannot be undone.")
                    .content(div().child("Are you sure you want to delete this item?"))
                    .action(button("cancel-delete", "Cancel").on_click(cx.listener(
                        |this, _ev, _window, cx| {
                            this.dialog_open = false;
                            cx.notify();
                        },
                    )))
                    .on_close(move |_window, cx| {
                        entity_close.update(cx, |this, cx| {
                            this.dialog_open = false;
                            cx.notify();
                        });
                    }),
            )
    }
}

#[derive(Debug)]
struct NodeSnap {
    id: accesskit::NodeId,
    role: accesskit::Role,
    label: Option<String>,
    value: Option<String>,
    description: Option<String>,
    numeric_value: Option<f64>,
    is_busy: bool,
    is_live: bool,
    is_modal: bool,
    is_selected: Option<bool>,
    is_expanded: Option<bool>,
    toggled: Option<accesskit::Toggled>,
    labelled_by: Vec<accesskit::NodeId>,
    described_by: Vec<accesskit::NodeId>,
}

fn snapshot_tree(platform: &mut PlatformApp) -> Vec<NodeSnap> {
    platform
        .accessibility_tree(WindowId::PRIMARY)
        .inspect_consumer_tree(|tree| {
            let mut out = Vec::new();
            let mut stack = vec![tree.state().root()];
            while let Some(node) = stack.pop() {
                let data = node.data();
                let label = if node.label_comes_from_value() {
                    node.value()
                } else {
                    node.label()
                };
                out.push(NodeSnap {
                    id: node.locate().0,
                    role: node.role(),
                    label,
                    value: node.value(),
                    description: data.description().map(|s| s.to_string()),
                    numeric_value: data.numeric_value(),
                    is_busy: data.is_busy(),
                    // Inherited: text inside a live region is live too.
                    is_live: node.live() != accesskit::Live::Off,
                    is_modal: data.is_modal(),
                    is_selected: data.is_selected(),
                    is_expanded: data.is_expanded(),
                    toggled: data.toggled(),
                    labelled_by: data.labelled_by().to_vec(),
                    described_by: data.described_by().to_vec(),
                });
                stack.extend(node.children());
            }
            out
        })
        .unwrap()
}

fn send_key(window: &mut Window, app: &mut App, key_name: &str) {
    let keycode = key_name_to_keycode(key_name).expect("valid key name");
    let ev = Event::Key {
        window_id: WindowId::PRIMARY,
        keycode,
        physical_keycode: keycode,
        pressed: true,
        echo: false,
        modifiers: Modifiers::default(),
    };
    window.handle_event(&ev, app);
}

#[test]
fn everyday_controls_publish_real_accesskit_semantics() {
    let mut platform = PlatformApp::new(PlatformConfig {
        backend: Backend::Headless,
        accessibility_mode: AccessibilityMode::Always,
        title: "Everyday Controls A11y".to_string(),
        ..Default::default()
    })
    .unwrap();
    let mut app = App::new();

    let notes = app.new_entity(|cx| {
        TextInputState::new_multiline(cx)
            .a11y_label("Notes")
            .with_text("Line 1\nLine 2")
    });
    let tip_focus = app.focus_handle();
    let select_focus = app.focus_handle();
    let menu_focus = app.focus_handle();
    let dialog_opener = app.focus_handle();

    let root = app.new_entity(|_| ControlsHarness {
        notes,
        selected_idx: Some(1),
        check_enabled: true,
        dialog_open: false,
        tip_focus: tip_focus.clone(),
        select_focus: select_focus.clone(),
        menu_focus: menu_focus.clone(),
        dialog_opener: dialog_opener.clone(),
    });

    let mut window = Window::new(WindowId::PRIMARY, size(px(800.0), px(600.0)), 1.0);

    // 1. Initial closed state: verify TextArea, ProgressIndicator (det + indet), Tooltip description, ComboBox.
    window.draw(&root, &mut app);
    window.sync_accessibility(&mut platform).unwrap();
    let nodes = snapshot_tree(&mut platform);

    let area = nodes
        .iter()
        .find(|n| {
            n.role == accesskit::Role::MultilineTextInput && n.label.as_deref() == Some("Notes")
        })
        .expect("MultilineTextInput node for Notes");
    assert_eq!(area.value.as_deref(), Some("Line 1\nLine 2"));

    let upload = nodes
        .iter()
        .find(|n| {
            n.role == accesskit::Role::ProgressIndicator
                && n.label.as_deref() == Some("Upload progress")
        })
        .expect("determinate ProgressIndicator");
    assert_eq!(upload.numeric_value, Some(0.6));
    assert!(!upload.is_busy);

    let syncing = nodes
        .iter()
        .find(|n| {
            n.role == accesskit::Role::ProgressIndicator && n.label.as_deref() == Some("Syncing")
        })
        .expect("indeterminate ProgressIndicator");
    assert!(syncing.is_busy);
    assert!(!syncing.is_live);

    // A status message: its text is announced when it changes.
    let saved = nodes
        .iter()
        .find(|n| n.label.as_deref() == Some("Saved"))
        .expect("status text");
    assert!(saved.is_live, "text inside a live region is live");

    let help = nodes
        .iter()
        .find(|n| n.role == accesskit::Role::Button && n.label.as_deref() == Some("Help"))
        .expect("Help button");
    assert_eq!(
        help.description.as_deref(),
        Some("Opens keyboard shortcut reference")
    );

    let combo = nodes
        .iter()
        .find(|n| n.role == accesskit::Role::ComboBox && n.label.as_deref() == Some("Theme"))
        .expect("ComboBox node for Theme");
    assert_eq!(combo.is_expanded, Some(false));

    // 2. Focus Help button -> Tooltip opens with Role::Tooltip and described_by relationship.
    window.focus(&tip_focus, &mut app);
    window.draw(&root, &mut app);
    window.sync_accessibility(&mut platform).unwrap();
    let nodes = snapshot_tree(&mut platform);
    let tip = nodes
        .iter()
        .find(|n| {
            n.role == accesskit::Role::Tooltip
                && n.label.as_deref() == Some("Opens keyboard shortcut reference")
        })
        .expect("Tooltip node when trigger focused");
    let help = nodes
        .iter()
        .find(|n| n.role == accesskit::Role::Button && n.label.as_deref() == Some("Help"))
        .expect("Help button");
    assert!(
        help.described_by.contains(&tip.id),
        "Help button described_by {:?} should contain tooltip {:?}",
        help.described_by,
        tip.id
    );

    // 3. Focus Select and open with Space -> ComboBox expanded, ListBox + ListBoxOption with selected=true.
    window.focus(&select_focus, &mut app);
    window.draw(&root, &mut app);
    send_key(&mut window, &mut app, "space");
    window.draw(&root, &mut app);
    window.sync_accessibility(&mut platform).unwrap();
    let nodes = snapshot_tree(&mut platform);
    let combo = nodes
        .iter()
        .find(|n| n.role == accesskit::Role::ComboBox && n.label.as_deref() == Some("Theme"))
        .expect("ComboBox node");
    assert_eq!(combo.is_expanded, Some(true));
    assert!(nodes.iter().any(|n| n.role == accesskit::Role::ListBox));
    let dark_opt = nodes
        .iter()
        .find(|n| n.role == accesskit::Role::ListBoxOption && n.label.as_deref() == Some("Dark"))
        .expect("Dark ListBoxOption");
    assert_eq!(dark_opt.is_selected, Some(true));
    let light_opt = nodes
        .iter()
        .find(|n| n.role == accesskit::Role::ListBoxOption && n.label.as_deref() == Some("Light"))
        .expect("Light ListBoxOption");
    assert_eq!(light_opt.is_selected, Some(false));

    // Close Select with Escape.
    send_key(&mut window, &mut app, "escape");
    window.draw(&root, &mut app);

    // 4. Open MenuButton with Enter -> Menu, MenuItem, MenuItemCheckBox (toggled=True), Splitter.
    window.focus(&menu_focus, &mut app);
    window.draw(&root, &mut app);
    send_key(&mut window, &mut app, "enter");
    window.draw(&root, &mut app);
    window.sync_accessibility(&mut platform).unwrap();
    let nodes = snapshot_tree(&mut platform);
    assert!(
        nodes.iter().any(|n| n.role == accesskit::Role::Menu),
        "Menu node should be published: {nodes:#?}"
    );
    assert!(
        nodes
            .iter()
            .any(|n| n.role == accesskit::Role::MenuItem && n.label.as_deref() == Some("Cut"))
    );
    let wrap_item = nodes
        .iter()
        .find(|n| {
            n.role == accesskit::Role::MenuItemCheckBox && n.label.as_deref() == Some("Word Wrap")
        })
        .expect("Word Wrap MenuItemCheckBox");
    assert_eq!(wrap_item.toggled, Some(accesskit::Toggled::True));
    assert!(
        nodes.iter().any(|n| n.role == accesskit::Role::Splitter),
        "Menu separator should publish Splitter role"
    );

    // Close Menu with Escape.
    send_key(&mut window, &mut app, "escape");
    window.draw(&root, &mut app);

    // 5. Open Modal Dialog -> Role::Dialog with is_modal, labelled_by -> title, described_by -> description,
    //    and background controls are inert (absent from AccessKit tree).
    window.focus(&dialog_opener, &mut app);
    window.draw(&root, &mut app);
    send_key(&mut window, &mut app, "enter");
    window.draw(&root, &mut app);
    window.sync_accessibility(&mut platform).unwrap();
    let nodes = snapshot_tree(&mut platform);

    let dlg = nodes
        .iter()
        .find(|n| n.role == accesskit::Role::Dialog)
        .expect("Dialog node when modal open");
    assert!(dlg.is_modal, "Dialog must publish modal=true");
    let title_node = nodes
        .iter()
        .find(|n| n.role == accesskit::Role::Label && n.label.as_deref() == Some("Delete item?"))
        .expect("Dialog title node");
    assert!(
        dlg.labelled_by.contains(&title_node.id),
        "Dialog labelled_by {:?} should reference title {:?}",
        dlg.labelled_by,
        title_node.id
    );
    let desc_node = nodes
        .iter()
        .find(|n| {
            n.role == accesskit::Role::Label && n.label.as_deref() == Some("This cannot be undone.")
        })
        .expect("Dialog description node");
    assert!(
        dlg.described_by.contains(&desc_node.id),
        "Dialog described_by {:?} should reference description {:?}",
        dlg.described_by,
        desc_node.id
    );
    assert!(
        !nodes
            .iter()
            .any(|n| n.role == accesskit::Role::ComboBox && n.label.as_deref() == Some("Theme")),
        "Background controls must be inert while modal dialog is open"
    );
}
