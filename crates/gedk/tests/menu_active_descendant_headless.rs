//! An open `Menu` keeps keyboard focus on its root panel and exposes the active item (including
//! checkbox/radio items and the active row of the deepest open submenu) as the AccessKit active
//! descendant, so screen readers follow keyboard navigation.
//!
//! One `PlatformApp` per test binary; assertions run against the in-process
//! `accesskit_consumer::Tree` that `AccessibilityServerAccessKit` feeds.

use gedk::platform::accesskit::{Role, Toggled};
use gedk::platform::{
    AccessibilityMode, AccessibilityRole, Backend, Modifiers, PlatformApp, PlatformConfig, WindowId,
};
use gedk::prelude::*;
use gedk::testing::TestApp;

struct MenuView {
    word_wrap: bool,
    alignment: usize,
    all_disabled: bool,
    last_action: String,
}

impl Render for MenuView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let on_open = cx.handler(|this: &mut Self, _, cx| {
            this.last_action = "Open".to_string();
            cx.notify();
        });
        let on_save = cx.handler(|this: &mut Self, _, cx| {
            this.last_action = "Save".to_string();
            cx.notify();
        });
        let on_wrap = cx.value_listener(|this: &mut Self, checked: bool, _, cx| {
            this.word_wrap = checked;
            this.last_action = format!("Wrap={checked}");
            cx.notify();
        });
        let on_left = cx.handler(|this: &mut Self, _, cx| {
            this.alignment = 0;
            this.last_action = "Left".to_string();
            cx.notify();
        });
        let on_center = cx.handler(|this: &mut Self, _, cx| {
            this.alignment = 1;
            this.last_action = "Center".to_string();
            cx.notify();
        });
        let on_png = cx.handler(|this: &mut Self, _, cx| {
            this.last_action = "PNG".to_string();
            cx.notify();
        });
        let on_svg = cx.handler(|this: &mut Self, _, cx| {
            this.last_action = "SVG".to_string();
            cx.notify();
        });

        let d = self.all_disabled;
        div().size_full().child(
            menu_button("file-menu", "File")
                .item(MenuItem::action("Open", on_open).disabled(d))
                .item(MenuItem::action("Save", on_save).disabled(d))
                .item(MenuItem::separator())
                .item(MenuItem::checkbox("Word Wrap", self.word_wrap, on_wrap).disabled(d))
                .item(MenuItem::radio("Align Left", self.alignment == 0, on_left).disabled(d))
                .item(MenuItem::radio("Align Center", self.alignment == 1, on_center).disabled(d))
                .item(
                    MenuItem::submenu(
                        "Export",
                        [
                            MenuItem::action("PNG", on_png),
                            MenuItem::action("SVG", on_svg),
                        ],
                    )
                    .disabled(d),
                ),
        )
    }
}

#[derive(Debug)]
struct NativeMenuState {
    /// Label of the node AccessKit reports as focused (the active descendant when one is set).
    focus: Option<String>,
    /// Role of the node AccessKit reports as focused.
    focus_role: Option<Role>,
    /// Toggled state of the node AccessKit reports as focused (for checkbox/radio menu items).
    focus_toggled: Option<Toggled>,
    /// Active descendant label reported by the root `"File"` `Role::Menu` panel, if present.
    root_menu_active: Option<String>,
    /// Number of `Role::Menu` panels currently in the AccessKit tree.
    menu_count: usize,
}

fn native_state(platform: &mut PlatformApp) -> NativeMenuState {
    platform
        .accessibility_tree(WindowId::PRIMARY)
        .inspect_consumer_tree(|tree| {
            let state = tree.state();
            let focus = state.focus();
            let mut root_menu_active = None;
            let mut menu_count = 0;
            let mut stack = vec![state.root()];
            while let Some(node) = stack.pop() {
                if node.role() == Role::Menu {
                    menu_count += 1;
                    if node.data().label() == Some("File") {
                        root_menu_active = node
                            .active_descendant()
                            .and_then(|n| n.data().label().map(str::to_owned));
                    }
                }
                stack.extend(node.children());
            }
            NativeMenuState {
                focus: focus
                    .as_ref()
                    .and_then(|n| n.data().label().map(str::to_owned)),
                focus_role: focus.as_ref().map(|n| n.role()),
                focus_toggled: focus.as_ref().and_then(|n| n.data().toggled()),
                root_menu_active,
                menu_count,
            }
        })
        .unwrap()
}

#[test]
fn open_menu_exposes_active_item_and_submenu_row_as_active_descendant() {
    let mut platform = PlatformApp::new(PlatformConfig {
        backend: Backend::Headless,
        accessibility_mode: AccessibilityMode::Always,
        title: "Menu Active Descendant".to_string(),
        ..Default::default()
    })
    .unwrap();
    let mut harness = TestApp::open_window(600.0, 400.0, |app| {
        app.new_entity(|_| MenuView {
            word_wrap: true,
            alignment: 0,
            all_disabled: false,
            last_action: String::new(),
        })
    });
    let sync = |harness: &mut TestApp<MenuView>, platform: &mut PlatformApp| {
        harness.window_mut().sync_accessibility(platform).unwrap();
        native_state(platform)
    };

    // Focus and open File menu: first navigable item ("Open") is active descendant & native focus.
    harness.press_key("tab", Modifiers::empty());
    harness.press_key("space", Modifiers::empty());
    assert_eq!(
        harness.focused_node().unwrap().role,
        AccessibilityRole::Menu,
        "keyboard focus must stay on the root menu panel"
    );
    let opened = sync(&mut harness, &mut platform);
    assert_eq!(opened.menu_count, 1);
    assert_eq!(
        opened.root_menu_active.as_deref(),
        Some("Open"),
        "{opened:?}"
    );
    assert_eq!(opened.focus.as_deref(), Some("Open"), "{opened:?}");
    assert_eq!(opened.focus_role, Some(Role::MenuItem));

    // Down moves highlight to "Save".
    harness.press_key("down", Modifiers::empty());
    let save = sync(&mut harness, &mut platform);
    assert_eq!(save.root_menu_active.as_deref(), Some("Save"), "{save:?}");
    assert_eq!(save.focus.as_deref(), Some("Save"), "{save:?}");
    assert_eq!(save.focus_role, Some(Role::MenuItem));

    // Down skips separator to checkbox item "Word Wrap" (checked = true).
    harness.press_key("down", Modifiers::empty());
    let wrap = sync(&mut harness, &mut platform);
    assert_eq!(
        wrap.root_menu_active.as_deref(),
        Some("Word Wrap"),
        "{wrap:?}"
    );
    assert_eq!(wrap.focus.as_deref(), Some("Word Wrap"), "{wrap:?}");
    assert_eq!(wrap.focus_role, Some(Role::MenuItemCheckBox));
    assert_eq!(wrap.focus_toggled, Some(Toggled::True));

    // Down moves to radio items "Align Left" (selected) and "Align Center" (unselected).
    harness.press_key("down", Modifiers::empty());
    let radio_left = sync(&mut harness, &mut platform);
    assert_eq!(
        radio_left.root_menu_active.as_deref(),
        Some("Align Left"),
        "{radio_left:?}"
    );
    assert_eq!(
        radio_left.focus.as_deref(),
        Some("Align Left"),
        "{radio_left:?}"
    );
    assert_eq!(radio_left.focus_role, Some(Role::MenuItemRadio));
    assert_eq!(radio_left.focus_toggled, Some(Toggled::True));

    harness.press_key("down", Modifiers::empty());
    let radio_center = sync(&mut harness, &mut platform);
    assert_eq!(
        radio_center.focus.as_deref(),
        Some("Align Center"),
        "{radio_center:?}"
    );
    assert_eq!(radio_center.focus_role, Some(Role::MenuItemRadio));
    assert_eq!(radio_center.focus_toggled, Some(Toggled::False));

    // Down moves to submenu item "Export"; Right opens submenu and moves active descendant to "PNG".
    harness.press_key("down", Modifiers::empty());
    let export = sync(&mut harness, &mut platform);
    assert_eq!(export.focus.as_deref(), Some("Export"), "{export:?}");
    assert_eq!(export.menu_count, 1);

    harness.press_key("right", Modifiers::empty());
    let sub_png = sync(&mut harness, &mut platform);
    assert_eq!(sub_png.menu_count, 2);
    assert_eq!(
        sub_png.root_menu_active.as_deref(),
        Some("PNG"),
        "{sub_png:?}"
    );
    assert_eq!(sub_png.focus.as_deref(), Some("PNG"), "{sub_png:?}");
    assert_eq!(sub_png.focus_role, Some(Role::MenuItem));

    // Down inside submenu moves active descendant to "SVG".
    harness.press_key("down", Modifiers::empty());
    let sub_svg = sync(&mut harness, &mut platform);
    assert_eq!(
        sub_svg.root_menu_active.as_deref(),
        Some("SVG"),
        "{sub_svg:?}"
    );
    assert_eq!(sub_svg.focus.as_deref(), Some("SVG"), "{sub_svg:?}");
    assert_eq!(sub_svg.focus_role, Some(Role::MenuItem));

    // Left closes the submenu and returns active descendant to "Export".
    harness.press_key("left", Modifiers::empty());
    let back_to_export = sync(&mut harness, &mut platform);
    assert_eq!(back_to_export.menu_count, 1);
    assert_eq!(
        back_to_export.root_menu_active.as_deref(),
        Some("Export"),
        "{back_to_export:?}"
    );
    assert_eq!(
        back_to_export.focus.as_deref(),
        Some("Export"),
        "{back_to_export:?}"
    );

    // Reopen submenu, move to "SVG", and press Enter: activates "SVG", closes menu, restores focus.
    harness.press_key("right", Modifiers::empty());
    harness.press_key("down", Modifiers::empty());
    harness.press_key("enter", Modifiers::empty());
    assert_eq!(harness.read_root().last_action, "SVG");
    let activated = sync(&mut harness, &mut platform);
    assert_eq!(activated.menu_count, 0, "{activated:?}");
    assert_eq!(activated.root_menu_active, None, "{activated:?}");
    assert_eq!(activated.focus.as_deref(), Some("File"), "{activated:?}");
    assert_eq!(activated.focus_role, Some(Role::Button));

    // Reopen, disable every item so no row is active: active descendant clears on the open panel.
    harness.press_key("space", Modifiers::empty());
    let reopened = sync(&mut harness, &mut platform);
    assert_eq!(reopened.focus.as_deref(), Some("Open"), "{reopened:?}");
    harness.update_root(|v, cx| {
        v.all_disabled = true;
        cx.notify();
    });
    let cleared = sync(&mut harness, &mut platform);
    assert_eq!(cleared.menu_count, 1, "{cleared:?}");
    assert_eq!(cleared.root_menu_active, None, "{cleared:?}");
    assert_eq!(cleared.focus.as_deref(), Some("File"), "{cleared:?}");
    assert_eq!(cleared.focus_role, Some(Role::Menu));

    // Escape closes the menu and restores focus to the trigger button.
    harness.press_key("escape", Modifiers::empty());
    let closed = sync(&mut harness, &mut platform);
    assert_eq!(closed.menu_count, 0, "{closed:?}");
    assert_eq!(closed.root_menu_active, None, "{closed:?}");
    assert_eq!(closed.focus.as_deref(), Some("File"), "{closed:?}");
    assert_eq!(closed.focus_role, Some(Role::Button));
}
