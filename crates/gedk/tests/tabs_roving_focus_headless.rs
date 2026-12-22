//! Tabs rove focus over their tabs (WAI-ARIA tabs pattern): only the selected tab is a Tab stop,
//! and the arrow keys, Home, End, and clicks move native focus to the newly selected Tab node,
//! not the tab list.
//!
//! One `PlatformApp` per test binary; assertions run against the in-process
//! `accesskit_consumer::Tree` that `AccessibilityServerAccessKit` feeds.

use gedk::platform::accesskit::Role;
use gedk::platform::{
    AccessibilityMode, Backend, Modifiers, PlatformApp, PlatformConfig, WindowId,
};
use gedk::prelude::*;
use gedk::testing::TestApp;

struct TabsView {
    selected: usize,
}

impl Render for TabsView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let on_change = cx.value_listener(|this: &mut Self, idx: usize, _, cx| {
            this.selected = idx;
            cx.notify();
        });
        div()
            .size_full()
            .flex_col()
            .child(button("before", "Before"))
            .child(
                tabs("pages", self.selected)
                    .items(["One", "Two", "Three"])
                    .on_change(on_change),
            )
            .child(button("after", "After"))
    }
}

/// `(role, label)` of the node AccessKit reports as focused, and the labels of selected tabs.
fn native_focus(
    harness: &mut TestApp<TabsView>,
    platform: &mut PlatformApp,
) -> (Option<(Role, Option<String>)>, Vec<String>) {
    harness
        .window_mut()
        .sync_accessibility(platform)
        .expect("sync accessibility");
    platform
        .accessibility_tree(WindowId::PRIMARY)
        .inspect_consumer_tree(|tree| {
            let state = tree.state();
            let focus = state
                .focus()
                .map(|n| (n.role(), n.data().label().map(str::to_owned)));
            let mut selected = Vec::new();
            let mut stack = vec![state.root()];
            while let Some(node) = stack.pop() {
                if node.role() == Role::Tab && node.data().is_selected() == Some(true) {
                    selected.push(node.data().label().unwrap_or_default().to_owned());
                }
                stack.extend(node.children());
            }
            (focus, selected)
        })
        .expect("consumer tree")
}

fn tab(label: &str) -> Option<(Role, Option<String>)> {
    Some((Role::Tab, Some(label.to_owned())))
}

#[test]
fn tabs_move_native_focus_to_the_selected_tab() {
    let mut platform = PlatformApp::new(PlatformConfig {
        backend: Backend::Headless,
        accessibility_mode: AccessibilityMode::Always,
        ..Default::default()
    })
    .expect("headless PlatformApp");
    let mut harness = TestApp::open_window(600.0, 400.0, |app| {
        app.new_entity(|_| TabsView { selected: 0 })
    });
    let mut check = |h: &mut TestApp<TabsView>, focus: &str, selected: usize| {
        let (native, selected_tabs) = native_focus(h, &mut platform);
        assert_eq!(native, tab(focus));
        assert_eq!(selected_tabs, vec![focus.to_owned()]);
        assert_eq!(h.read_root().selected, selected);
    };

    harness.press_key("tab", Modifiers::empty());
    harness.press_key("tab", Modifiers::empty());
    check(&mut harness, "One", 0);

    harness.press_key("right", Modifiers::empty());
    check(&mut harness, "Two", 1);
    harness.press_key("end", Modifiers::empty());
    check(&mut harness, "Three", 2);
    harness.press_key("right", Modifiers::empty());
    check(&mut harness, "One", 0);
    harness.press_key("left", Modifiers::empty());
    check(&mut harness, "Three", 2);
    harness.press_key("home", Modifiers::empty());
    check(&mut harness, "One", 0);

    // Only the selected tab is in the Tab order, in both directions.
    harness.press_key("right", Modifiers::empty());
    harness.press_key("tab", Modifiers::empty());
    assert_eq!(
        harness.focused_node().and_then(|n| n.name).as_deref(),
        Some("After")
    );
    harness.press_key("tab", Modifiers::SHIFT);
    check(&mut harness, "Two", 1);
    harness.press_key("tab", Modifiers::SHIFT);
    assert_eq!(
        harness.focused_node().and_then(|n| n.name).as_deref(),
        Some("Before")
    );

    // A click selects the tab and focuses it.
    harness.click_by_name("Three");
    check(&mut harness, "Three", 2);
}
