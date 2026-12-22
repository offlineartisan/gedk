//! An open `Select` keeps keyboard focus on its combobox and exposes the highlighted option as the
//! AccessKit active descendant, so screen readers follow the arrow keys (WAI-ARIA select-only
//! combobox).
//!
//! One `PlatformApp` per test binary; assertions run against the in-process
//! `accesskit_consumer::Tree` that `AccessibilityServerAccessKit` feeds.

use gedk::platform::accesskit::Role;
use gedk::platform::{
    AccessibilityMode, AccessibilityRole, Backend, Modifiers, PlatformApp, PlatformConfig, WindowId,
};
use gedk::prelude::*;
use gedk::testing::TestApp;

struct SelectView {
    chosen: usize,
}

impl Render for SelectView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let on_change = cx.value_listener(|this: &mut Self, idx: usize, _, cx| {
            this.chosen = idx;
            cx.notify();
        });
        div().size_full().child(
            select("animal", Some(self.chosen))
                .label("Animal")
                .options(["Cat", "Dog", "Fox"])
                .on_change(on_change),
        )
    }
}

#[derive(Debug)]
struct NativeState {
    /// Label of the node AccessKit reports as focused (the active descendant when one is set).
    focus: Option<String>,
    /// Role of the node AccessKit reports as focused.
    focus_role: Option<Role>,
    /// Label of the combobox's active descendant.
    combo_active: Option<String>,
    /// `(label, selected)` for every list box option.
    options: Vec<(String, Option<bool>)>,
}

fn native_state(platform: &mut PlatformApp) -> NativeState {
    platform
        .accessibility_tree(WindowId::PRIMARY)
        .inspect_consumer_tree(|tree| {
            let state = tree.state();
            let focus = state.focus();
            let mut combo_active = None;
            let mut options = Vec::new();
            let mut stack = vec![state.root()];
            while let Some(node) = stack.pop() {
                let data = node.data();
                match node.role() {
                    Role::ComboBox => {
                        combo_active = node
                            .active_descendant()
                            .and_then(|n| n.data().label().map(str::to_owned));
                    }
                    Role::ListBoxOption => options.push((
                        data.label().unwrap_or_default().to_owned(),
                        data.is_selected(),
                    )),
                    _ => {}
                }
                stack.extend(node.children());
            }
            options.sort();
            NativeState {
                focus: focus
                    .as_ref()
                    .and_then(|n| n.data().label().map(str::to_owned)),
                focus_role: focus.as_ref().map(|n| n.role()),
                combo_active,
                options,
            }
        })
        .unwrap()
}

#[test]
fn open_select_exposes_highlighted_option_as_active_descendant() {
    let mut platform = PlatformApp::new(PlatformConfig {
        backend: Backend::Headless,
        accessibility_mode: AccessibilityMode::Always,
        title: "Select Active Descendant".to_string(),
        ..Default::default()
    })
    .unwrap();
    let mut harness = TestApp::open_window(600.0, 400.0, |app| {
        app.new_entity(|_| SelectView { chosen: 0 })
    });
    let sync = |harness: &mut TestApp<SelectView>, platform: &mut PlatformApp| {
        harness.window_mut().sync_accessibility(platform).unwrap();
        native_state(platform)
    };

    // Focus and open: the committed option is highlighted and active.
    harness.press_key("tab", Modifiers::empty());
    harness.press_key("space", Modifiers::empty());
    let opened = sync(&mut harness, &mut platform);
    assert_eq!(opened.combo_active.as_deref(), Some("Cat"), "{opened:?}");
    assert_eq!(opened.focus.as_deref(), Some("Cat"), "{opened:?}");
    assert_eq!(opened.focus_role, Some(Role::ListBoxOption));

    // Down moves the highlight: the native tree follows while keyboard focus stays on the trigger.
    harness.press_key("down", Modifiers::empty());
    assert_eq!(
        harness.focused_node().unwrap().role,
        AccessibilityRole::ComboBox,
        "keyboard focus must stay on the combobox"
    );
    let moved = sync(&mut harness, &mut platform);
    assert_eq!(moved.combo_active.as_deref(), Some("Dog"), "{moved:?}");
    assert_eq!(moved.focus.as_deref(), Some("Dog"), "{moved:?}");
    assert_eq!(
        moved.options,
        vec![
            ("Cat".to_string(), Some(false)),
            ("Dog".to_string(), Some(true)),
            ("Fox".to_string(), Some(false)),
        ],
        "the highlighted option is the selected one while open"
    );

    // Enter commits Dog and closes: focus returns to the combobox itself.
    harness.press_key("enter", Modifiers::empty());
    assert_eq!(harness.read_root().chosen, 1);
    let closed = sync(&mut harness, &mut platform);
    assert_eq!(closed.combo_active, None, "{closed:?}");
    assert_eq!(closed.focus.as_deref(), Some("Animal"), "{closed:?}");
    assert_eq!(closed.focus_role, Some(Role::ComboBox));
    assert!(closed.options.is_empty());

    // Reopen and press Escape: the active descendant is cleared with the popup.
    harness.press_key("space", Modifiers::empty());
    harness.press_key("down", Modifiers::empty());
    let reopened = sync(&mut harness, &mut platform);
    assert_eq!(reopened.focus.as_deref(), Some("Fox"), "{reopened:?}");
    harness.press_key("escape", Modifiers::empty());
    let cancelled = sync(&mut harness, &mut platform);
    assert_eq!(cancelled.combo_active, None);
    assert_eq!(cancelled.focus_role, Some(Role::ComboBox));
    assert_eq!(harness.read_root().chosen, 1);
}
