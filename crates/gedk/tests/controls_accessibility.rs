//! Built-in controls publish the AccessKit state screen readers read: tabs report `selected`
//! inside a tab list, and radio groups have the RadioGroup role.
//!
//! One `PlatformApp` per test binary, so every scenario runs inside the single test below.

use gedk::AnyElement;
use gedk::prelude::*;
use gedk_platform::accesskit::{Role, Toggled};
use gedk_platform::{AccessibilityMode, Backend, PlatformApp, PlatformConfig, WindowId};

#[derive(Debug, PartialEq)]
struct Seen {
    role: Role,
    label: Option<String>,
    selected: Option<bool>,
    toggled: Option<Toggled>,
    parent_role: Option<Role>,
}

fn snapshot(platform: &mut PlatformApp) -> Vec<Seen> {
    platform
        .accessibility_tree(WindowId::PRIMARY)
        .inspect_consumer_tree(|tree| {
            let mut out = Vec::new();
            let mut stack = vec![(tree.state().root(), None)];
            while let Some((node, parent_role)) = stack.pop() {
                out.push(Seen {
                    role: node.role(),
                    label: node.label(),
                    selected: node.is_selected(),
                    toggled: node.toggled(),
                    parent_role,
                });
                stack.extend(node.children().map(|child| (child, Some(node.role()))));
            }
            out
        })
        .expect("consumer tree")
}

fn find<'a>(nodes: &'a [Seen], role: Role, label: &str) -> &'a Seen {
    nodes
        .iter()
        .find(|n| n.role == role && n.label.as_deref() == Some(label))
        .unwrap_or_else(|| panic!("no {role:?} {label:?} in {nodes:#?}"))
}

fn controls(selected_tab: usize) -> AnyElement {
    div()
        .flex_col()
        .child(tabs("pages", selected_tab).items(["First", "Second"]))
        .child(
            radio_group("size", "Size")
                .child(radio("s", "Small", true))
                .child(radio("l", "Large", false)),
        )
        .into_any_element()
}

#[test]
fn tabs_report_selected_and_radio_groups_their_role() {
    let mut platform = PlatformApp::new(PlatformConfig {
        backend: Backend::Headless,
        accessibility_mode: AccessibilityMode::Always,
        ..Default::default()
    })
    .expect("headless PlatformApp");
    let mut app = App::new();
    let mut window = Window::new(WindowId::PRIMARY, Size::new(px(400.0), px(300.0)), 1.0);

    window.draw_element(controls(1), &mut app);
    window.sync_accessibility(&mut platform).expect("sync");
    let nodes = snapshot(&mut platform);
    let first = find(&nodes, Role::Tab, "First");
    let second = find(&nodes, Role::Tab, "Second");
    assert_eq!(first.selected, Some(false), "{first:?}");
    assert_eq!(second.selected, Some(true), "{second:?}");
    assert_eq!(
        first.toggled, None,
        "a tab is selected, not toggled: {first:?}"
    );
    assert_eq!(first.parent_role, Some(Role::TabList), "{first:?}");
    find(&nodes, Role::RadioGroup, "Size");
    let small = find(&nodes, Role::RadioButton, "Small");
    assert_eq!(small.toggled, Some(Toggled::True));
    assert_eq!(small.parent_role, Some(Role::RadioGroup));

    // Changing the selection updates the published state.
    window.draw_element(controls(0), &mut app);
    window.sync_accessibility(&mut platform).expect("sync");
    let nodes = snapshot(&mut platform);
    assert_eq!(find(&nodes, Role::Tab, "First").selected, Some(true));
    assert_eq!(find(&nodes, Role::Tab, "Second").selected, Some(false));
}
