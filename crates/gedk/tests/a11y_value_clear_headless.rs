//! Clearing a string property must clear it in the native AccessKit tree, not only in the
//! element's accessibility spec.
//!
//! One `PlatformApp` per test binary, so every case runs inside the single test below and asserts
//! on the in-process `accesskit_consumer::Tree` that `AccessibilityServerAccessKit` feeds.

use gedk::platform::{
    AccessibilityMode, AccessibilityRole, Backend, Modifiers, PlatformApp, PlatformConfig, WindowId,
};
use gedk::prelude::*;
use gedk::testing::TestApp;

struct ClearView {
    query: Entity<TextInputState>,
    status_value: Option<String>,
    status_description: Option<String>,
    status_tooltip: Option<String>,
    badge_name: Option<String>,
}

impl Render for ClearView {
    fn render(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
        let mut status = div()
            .id("status")
            .w(px(120.0))
            .h(px(24.0))
            .a11y_role(AccessibilityRole::Button)
            .a11y_name("Status");
        if let Some(value) = &self.status_value {
            status = status.a11y_value(value.clone());
        }
        if let Some(description) = &self.status_description {
            status = status.a11y_description(description.clone());
        }
        if let Some(tooltip) = &self.status_tooltip {
            status = status.a11y_tooltip(tooltip.clone());
        }
        let mut badge = div()
            .id("badge")
            .w(px(40.0))
            .h(px(24.0))
            .a11y_role(AccessibilityRole::Image);
        if let Some(name) = &self.badge_name {
            badge = badge.a11y_name(name.clone());
        }
        div()
            .size_full()
            .flex()
            .flex_col()
            .child(text_input(&self.query))
            .child(status)
            .child(badge)
    }
}

#[derive(Debug, Default)]
struct NativeNode {
    label: Option<String>,
    value: Option<String>,
    description: Option<String>,
    tooltip: Option<String>,
}

/// Returns the first native node with `role` whose label matches `label` (any label when `None`).
fn native_node(
    platform: &mut PlatformApp,
    role: gedk::platform::accesskit::Role,
    label: Option<&str>,
) -> NativeNode {
    platform
        .accessibility_tree(WindowId::PRIMARY)
        .inspect_consumer_tree(|tree| {
            let mut stack = vec![tree.state().root()];
            while let Some(node) = stack.pop() {
                let data = node.data();
                if node.role() == role && (label.is_none() || data.label() == label) {
                    return Some(NativeNode {
                        label: data.label().map(str::to_owned),
                        value: data.value().map(str::to_owned),
                        description: data.description().map(str::to_owned),
                        tooltip: data.tooltip().map(str::to_owned),
                    });
                }
                stack.extend(node.children());
            }
            None
        })
        .unwrap()
        .unwrap_or_else(|| panic!("no native {role:?} node labelled {label:?}"))
}

#[test]
fn cleared_string_properties_reach_the_native_accesskit_tree() {
    use gedk::platform::accesskit::Role;

    let mut platform = PlatformApp::new(PlatformConfig {
        backend: Backend::Headless,
        accessibility_mode: AccessibilityMode::Always,
        title: "A11y Value Clear".to_string(),
        ..Default::default()
    })
    .unwrap();
    let mut harness = TestApp::open_window(600.0, 400.0, |app| {
        let query = app.new_entity(|cx| {
            TextInputState::new(cx)
                .with_text("previous contents")
                .a11y_label("Query")
        });
        app.new_entity(|_| ClearView {
            query,
            status_value: Some("Busy".to_string()),
            status_description: Some("Shows the sync state".to_string()),
            status_tooltip: Some("Last synced a minute ago".to_string()),
            badge_name: Some("Online".to_string()),
        })
    });
    harness
        .window_mut()
        .sync_accessibility(&mut platform)
        .unwrap();

    let query = native_node(&mut platform, Role::TextInput, Some("Query"));
    assert_eq!(query.value.as_deref(), Some("previous contents"));
    let status = native_node(&mut platform, Role::Button, Some("Status"));
    assert_eq!(status.value.as_deref(), Some("Busy"));
    assert_eq!(status.description.as_deref(), Some("Shows the sync state"));
    assert_eq!(status.tooltip.as_deref(), Some("Last synced a minute ago"));
    assert_eq!(
        native_node(&mut platform, Role::Image, None)
            .label
            .as_deref(),
        Some("Online")
    );

    // Select all and delete: the field's value becomes empty, natively too.
    harness.press_key("tab", Modifiers::empty());
    harness.press_key("a", Modifiers::CTRL);
    harness.press_key("backspace", Modifiers::empty());
    assert_eq!(
        harness.find_by_name("Query").unwrap().value.as_deref(),
        Some("")
    );
    harness
        .window_mut()
        .sync_accessibility(&mut platform)
        .unwrap();
    let query = native_node(&mut platform, Role::TextInput, Some("Query"));
    assert_eq!(
        query.value.as_deref(),
        Some(""),
        "a cleared text field must not keep its old native value"
    );

    // Typing again after the empty state publishes the new value.
    harness.type_text("new");
    harness
        .window_mut()
        .sync_accessibility(&mut platform)
        .unwrap();
    let query = native_node(&mut platform, Role::TextInput, Some("Query"));
    assert_eq!(query.value.as_deref(), Some("new"));

    // Removing the value, description, tooltip and name entirely removes them natively.
    harness.update_root(|view, cx| {
        view.status_value = None;
        view.status_description = None;
        view.status_tooltip = None;
        view.badge_name = None;
        cx.notify();
    });
    harness
        .window_mut()
        .sync_accessibility(&mut platform)
        .unwrap();
    let status = native_node(&mut platform, Role::Button, Some("Status"));
    assert_eq!(status.value, None, "removed value must not linger natively");
    assert_eq!(status.description, None);
    assert_eq!(status.tooltip, None);
    assert_eq!(native_node(&mut platform, Role::Image, None).label, None);

    // And an empty value set on a node without one is published as empty.
    harness.update_root(|view, cx| {
        view.status_value = Some(String::new());
        cx.notify();
    });
    harness
        .window_mut()
        .sync_accessibility(&mut platform)
        .unwrap();
    let status = native_node(&mut platform, Role::Button, Some("Status"));
    assert_eq!(status.value.as_deref(), Some(""));
}
