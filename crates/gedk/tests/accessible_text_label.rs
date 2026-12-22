//! Accessible static text reaches assistive technology with its text as the label.
//!
//! AccessKit names `Label` nodes from their value, so a `StaticText` node published with only a
//! name used to appear unnamed in AT-SPI, UI Automation and NSAccessibility.
//!
//! One `PlatformApp` per test binary, so this file holds a single scenario.

use gedk::platform::{
    AccessibilityMode, Backend, PlatformApp, PlatformConfig, WindowId, accesskit,
};
use gedk::prelude::*;

struct Labels;

impl Render for Labels {
    fn render(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
        div()
            .size_full()
            .flex()
            .flex_col()
            .child(TextElement::new("Marked accessible").accessible())
            .child("Plain text is published by default")
            .child(TextElement::new("Decorative text stays out of the tree").decorative())
            .child(
                div()
                    .a11y_role(AccessibilityRole::StaticText)
                    .a11y_name("Named static text")
                    .child("visible"),
            )
            .child(
                div()
                    .a11y_role(AccessibilityRole::Button)
                    .a11y_name("Named button")
                    .child("button"),
            )
    }
}

#[test]
fn static_text_label_comes_from_its_text() {
    let mut platform = PlatformApp::new(PlatformConfig {
        backend: Backend::Headless,
        accessibility_mode: AccessibilityMode::Always,
        title: "Accessible labels".to_string(),
        ..Default::default()
    })
    .unwrap();
    let mut app = App::new();
    let root = app.new_entity(|_| Labels);
    let mut window = Window::new(WindowId::PRIMARY, size(px(400.0), px(300.0)), 1.0);
    window.draw(&root, &mut app);
    window.sync_accessibility(&mut platform).unwrap();

    let labels = names(&mut platform);
    let has = |role: accesskit::Role, text: &str| {
        labels
            .iter()
            .any(|(r, l)| *r == role && l.as_deref() == Some(text))
    };
    assert!(
        has(accesskit::Role::Window, "Accessible labels"),
        "the window root should be named after the window title: {labels:?}"
    );
    assert!(
        has(accesskit::Role::Label, "Marked accessible"),
        "TextElement::accessible() should be named with its text: {labels:?}"
    );
    assert!(
        has(accesskit::Role::Label, "Named static text"),
        "a StaticText div's a11y_name should become its accessible name: {labels:?}"
    );
    assert!(
        has(accesskit::Role::Button, "Named button"),
        "non-text roles keep using the name: {labels:?}"
    );
    assert!(
        has(accesskit::Role::Label, "Plain text is published by default"),
        "plain text is published by default: {labels:?}"
    );
    assert!(
        !labels
            .iter()
            .any(|(_, l)| l.as_deref() == Some("Decorative text stays out of the tree")),
        "decorative text is not published: {labels:?}"
    );

    platform
        .set_window_title(WindowId::PRIMARY, "Renamed window")
        .unwrap();
    window.sync_accessibility(&mut platform).unwrap();
    let labels = names(&mut platform);
    assert!(
        labels
            .iter()
            .any(|(r, l)| *r == accesskit::Role::Window && l.as_deref() == Some("Renamed window")),
        "set_window_title should rename the window root: {labels:?}"
    );
}

/// Every node's role and accessible name, using the rule AccessKit's AT-SPI, UIA and macOS
/// adapters use for the name.
fn names(platform: &mut PlatformApp) -> Vec<(accesskit::Role, Option<String>)> {
    platform
        .accessibility_tree(WindowId::PRIMARY)
        .inspect_consumer_tree(|tree| {
            let mut out = Vec::new();
            let mut stack = vec![tree.state().root()];
            while let Some(node) = stack.pop() {
                let name = if node.label_comes_from_value() {
                    node.value()
                } else {
                    node.label()
                };
                out.push((node.role(), name));
                stack.extend(node.children());
            }
            out
        })
        .unwrap()
}
