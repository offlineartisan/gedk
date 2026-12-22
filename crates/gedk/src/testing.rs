//! Ergonomic, display-server-free test harness (`TestApp`, `TestNode`) for writing fast
//! deterministic UI tests in ordinary `#[test]` functions.
//!
//! Because [`TestApp`] runs directly on [`App`], [`Window`], and [`MemoryPlatformHost`]
//! without instantiating a process-global [`gedk_platform::PlatformApp`], you can put
//! arbitrarily many `#[test]` functions in a single test binary.
//!
//! ```
//! use gedk::prelude::*;
//! use gedk::testing::TestApp;
//!
//! struct Counter {
//!     count: u32,
//!     btn: FocusHandle,
//! }
//!
//! impl Render for Counter {
//!     fn render(&mut self, _win: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
//!         let click = cx.listener(|this: &mut Self, _: &ClickEvent, _, cx| {
//!             this.count += 1;
//!             cx.notify();
//!         });
//!         div()
//!             .flex_col()
//!             .child(format!("Count: {}", self.count))
//!             .child(button("inc", "Increment").track_focus(&self.btn).on_click(click))
//!     }
//! }
//!
//! let mut harness = TestApp::open_window(400.0, 200.0, |cx| {
//!     cx.new_entity(|cx| Counter {
//!         count: 0,
//!         btn: cx.focus_handle().tab_index(0),
//!     })
//! });
//! harness.assert_has_text("Count: 0");
//! assert!(harness.click_by_name("Increment"));
//! harness.assert_has_text("Count: 1");
//! ```

use std::time::Duration;

use gedk_platform::{
    AccessibilityPreferences, AccessibilityRole, Appearance, KeyLocation, Modifiers, PlatformEvent,
    WindowId,
};

use crate::app::App;
use crate::element::Render;
use crate::entity::Entity;
use crate::focus::FocusId;
use crate::geometry::{Bounds, Pixels, Size, px};
use crate::platform_services::{MemoryPlatformHost, PlatformServiceHost, PlatformServices};
use crate::window::Window;

/// Snapshot of a single accessibility node produced by the latest frame of [`TestApp`].
#[derive(Debug, Clone)]
pub struct TestNode {
    pub key: u64,
    pub parent_key: Option<u64>,
    pub role: AccessibilityRole,
    pub name: Option<String>,
    pub value: Option<String>,
    pub description: Option<String>,
    pub tooltip: Option<String>,
    pub bounds: Bounds<Pixels>,
    pub checked: Option<bool>,
    pub selected: Option<bool>,
    pub expanded: Option<bool>,
    pub disabled: bool,
    pub hidden: bool,
    pub modal: bool,
    pub busy: bool,
    pub live: bool,
    pub read_only: bool,
    pub numeric_value: Option<(f64, f64, f64, f64)>,
    pub labelled_by: Vec<u64>,
    pub described_by: Vec<u64>,
    pub active_descendant: Option<u64>,
    pub focus_id: Option<FocusId>,
}

impl TestNode {
    /// Returns the logical center `(x, y)` of this node's bounding box.
    pub fn center(&self) -> (f32, f32) {
        (
            self.bounds.origin.x.0 + self.bounds.size.width.0 * 0.5,
            self.bounds.origin.y.0 + self.bounds.size.height.0 * 0.5,
        )
    }
}

/// Self-contained headless UI test harness driving a single view inside a virtual window.
pub struct TestApp<V: Render + 'static> {
    app: App,
    window: Window,
    root: Entity<V>,
    host: MemoryPlatformHost,
}

impl<V: Render + 'static> TestApp<V> {
    /// Creates a new `TestApp` with a virtual `width × height` window and draws the initial frame.
    pub fn open_window(width: f32, height: f32, build: impl FnOnce(&mut App) -> Entity<V>) -> Self {
        let host = MemoryPlatformHost::new();
        let mut app = App::new();
        app.attach_platform_services(PlatformServices::new(host.clone()));
        let root = build(&mut app);
        let mut window = Window::new(WindowId::PRIMARY, Size::new(px(width), px(height)), 1.0);
        window.set_os_preferences(
            host.appearance().unwrap_or(Appearance::Dark),
            host.accessibility_preferences().unwrap_or_default(),
        );
        window.draw(&root, &mut app);
        Self {
            app,
            window,
            root,
            host,
        }
    }

    pub fn app(&self) -> &App {
        &self.app
    }

    pub fn app_mut(&mut self) -> &mut App {
        &mut self.app
    }

    pub fn window(&self) -> &Window {
        &self.window
    }

    pub fn window_mut(&mut self) -> &mut Window {
        &mut self.window
    }

    pub fn root(&self) -> &Entity<V> {
        &self.root
    }

    pub fn read_root(&self) -> &V {
        self.root.read(&self.app)
    }

    pub fn update_root<R>(
        &mut self,
        f: impl FnOnce(&mut V, &mut crate::app::Context<V>) -> R,
    ) -> R {
        let out = self.app.update_entity(&self.root, f);
        self.draw();
        out
    }

    /// Drains foreground tasks/timers, ticks animations, and redraws if dirty.
    pub fn draw(&mut self) {
        self.app.drain_foreground_tasks();
        self.window.tick_animation_clock();
        self.window.draw_if_needed(&self.root, &mut self.app);
    }

    /// Forces an unconditional redraw of the root view.
    pub fn force_draw(&mut self) {
        self.app.drain_foreground_tasks();
        self.window.tick_animation_clock();
        self.window.draw(&self.root, &mut self.app);
    }

    /// Returns snapshots of all accessibility nodes emitted on the latest draw.
    pub fn nodes(&self) -> Vec<TestNode> {
        self.window
            .accessibility_specs()
            .iter()
            .map(|s| TestNode {
                key: s.key,
                parent_key: s.parent_key,
                role: s.role,
                name: s.name.clone(),
                value: s.value.clone(),
                description: s.description.clone(),
                tooltip: s.tooltip.clone(),
                bounds: s.bounds,
                checked: s.checked,
                selected: s.selected,
                expanded: s.expanded,
                disabled: s.disabled,
                hidden: s.hidden,
                modal: s.modal,
                busy: s.busy,
                live: s.live,
                read_only: s.read_only,
                numeric_value: s.numeric_value,
                labelled_by: s.labelled_by.clone(),
                described_by: s.described_by.clone(),
                active_descendant: s.active_descendant,
                focus_id: s.focus_id,
            })
            .collect()
    }

    /// Finds the first accessibility node whose name matches `name` exactly.
    pub fn find_by_name(&self, name: &str) -> Option<TestNode> {
        self.nodes()
            .into_iter()
            .find(|n| n.name.as_deref() == Some(name))
    }

    /// Finds the first accessibility node whose name contains `substring`.
    pub fn find_by_name_contains(&self, substring: &str) -> Option<TestNode> {
        self.nodes()
            .into_iter()
            .find(|n| n.name.as_deref().is_some_and(|s| s.contains(substring)))
    }

    /// Returns all accessibility nodes with the given [`AccessibilityRole`].
    pub fn find_by_role(&self, role: AccessibilityRole) -> Vec<TestNode> {
        self.nodes()
            .into_iter()
            .filter(|n| n.role == role)
            .collect()
    }

    /// Returns all visible accessible text strings (`StaticText` names) in tree order.
    pub fn text_content(&self) -> Vec<String> {
        self.window
            .accessibility_specs()
            .iter()
            .filter(|s| s.role == AccessibilityRole::StaticText && !s.hidden)
            .filter_map(|s| s.name.clone())
            .collect()
    }

    /// Panics with a helpful dump of visible text if no accessible text node contains `needle`.
    #[track_caller]
    pub fn assert_has_text(&self, needle: &str) {
        let texts = self.text_content();
        assert!(
            texts.iter().any(|t| t.contains(needle)),
            "expected accessible text containing {needle:?}, found: {texts:?}"
        );
    }

    /// Panics if no accessibility node with `(role, name)` exists.
    #[track_caller]
    pub fn assert_has_node(&self, role: AccessibilityRole, name: &str) {
        let found = self
            .nodes()
            .into_iter()
            .any(|n| n.role == role && n.name.as_deref() == Some(name));
        assert!(
            found,
            "expected accessibility node ({role:?}, {name:?}), found: {:?}",
            self.nodes()
                .iter()
                .map(|n| (n.role, n.name.as_deref()))
                .collect::<Vec<_>>()
        );
    }

    /// Moves the pointer to `(x, y)`, presses and releases the left mouse button, and redraws.
    pub fn click_at(&mut self, x: f32, y: f32) {
        self.move_mouse(x, y);
        self.window.handle_platform_event(
            &PlatformEvent::PointerButton {
                window_id: WindowId::PRIMARY,
                button: 1,
                pressed: true,
                x,
                y,
                modifiers: Modifiers::empty(),
            },
            &mut self.app,
        );
        self.window.handle_platform_event(
            &PlatformEvent::PointerButton {
                window_id: WindowId::PRIMARY,
                button: 1,
                pressed: false,
                x,
                y,
                modifiers: Modifiers::empty(),
            },
            &mut self.app,
        );
        self.draw();
    }

    /// Moves the pointer to `(x, y)`, presses the left mouse button without releasing it, and
    /// redraws. Follow with [`Self::move_mouse`] to drag and [`Self::release_mouse_at`].
    pub fn press_mouse_at(&mut self, x: f32, y: f32) {
        self.move_mouse(x, y);
        self.left_button(true, x, y);
    }

    /// Releases the left mouse button at `(x, y)` and redraws.
    pub fn release_mouse_at(&mut self, x: f32, y: f32) {
        self.left_button(false, x, y);
    }

    fn left_button(&mut self, pressed: bool, x: f32, y: f32) {
        self.window.handle_platform_event(
            &PlatformEvent::PointerButton {
                window_id: WindowId::PRIMARY,
                button: 1,
                pressed,
                x,
                y,
                modifiers: Modifiers::empty(),
            },
            &mut self.app,
        );
        self.draw();
    }

    /// Moves the pointer to `(x, y)` and redraws.
    pub fn move_mouse(&mut self, x: f32, y: f32) {
        self.window.handle_platform_event(
            &PlatformEvent::PointerMoved {
                window_id: WindowId::PRIMARY,
                x,
                y,
                delta_x: 0.0,
                delta_y: 0.0,
                modifiers: Modifiers::empty(),
            },
            &mut self.app,
        );
        self.draw();
    }

    /// Moves the pointer to `(x, y)`, presses and releases the right mouse button, and redraws.
    pub fn right_click_at(&mut self, x: f32, y: f32) {
        self.move_mouse(x, y);
        self.window.handle_platform_event(
            &PlatformEvent::PointerButton {
                window_id: WindowId::PRIMARY,
                button: 2,
                pressed: true,
                x,
                y,
                modifiers: Modifiers::empty(),
            },
            &mut self.app,
        );
        self.window.handle_platform_event(
            &PlatformEvent::PointerButton {
                window_id: WindowId::PRIMARY,
                button: 2,
                pressed: false,
                x,
                y,
                modifiers: Modifiers::empty(),
            },
            &mut self.app,
        );
        self.draw();
    }

    /// Right-clicks the center of the accessibility node with exact name `name`.
    pub fn right_click_by_name(&mut self, name: &str) -> bool {
        let Some(node) = self.find_by_name(name) else {
            return false;
        };
        let (cx, cy) = node.center();
        self.right_click_at(cx, cy);
        true
    }

    /// Simulates the pointer leaving the window and redraws.
    pub fn pointer_exit(&mut self) {
        self.window.handle_platform_event(
            &PlatformEvent::PointerExited {
                window_id: WindowId::PRIMARY,
            },
            &mut self.app,
        );
        self.draw();
    }

    /// Sends an IME preedit event to the currently focused element and redraws.
    pub fn send_ime_preedit(&mut self, text: &str, cursor_start: i32, cursor_end: i32) {
        self.window.handle_platform_event(
            &PlatformEvent::ImePreedit {
                window_id: WindowId::PRIMARY,
                text: text.to_string(),
                cursor_start,
                cursor_end,
            },
            &mut self.app,
        );
        self.draw();
    }

    /// Sends an IME commit event to the currently focused element and redraws.
    pub fn send_ime_commit(&mut self, text: &str) {
        self.window.handle_platform_event(
            &PlatformEvent::ImeCommit {
                window_id: WindowId::PRIMARY,
                text: text.to_string(),
            },
            &mut self.app,
        );
        self.draw();
    }

    /// Returns the currently focused accessibility node, if any.
    pub fn focused_node(&self) -> Option<TestNode> {
        let fid = self.window.focused_id()?;
        self.nodes().into_iter().find(|n| n.focus_id == Some(fid))
    }

    /// Finds the accessibility node with exact name `name`, clicks its center, and returns `true`
    /// if the node was found.
    pub fn click_by_name(&mut self, name: &str) -> bool {
        let Some(node) = self.find_by_name(name) else {
            return false;
        };
        let (cx, cy) = node.center();
        self.click_at(cx, cy);
        true
    }

    /// Performs assistive technology's default action (Click) on the enabled node named
    /// `name`, as a screen reader would, and redraws. Returns whether a node handled it.
    pub fn a11y_click_by_name(&mut self, name: &str) -> bool {
        let handler = self
            .window
            .accessibility_specs()
            .iter()
            .find(|s| !s.hidden && !s.disabled && s.name.as_deref() == Some(name))
            .and_then(|s| s.on_click.clone());
        let Some(handler) = handler else {
            return false;
        };
        handler(&mut self.window, &mut self.app);
        self.app.flush_effects();
        self.draw();
        true
    }

    /// Sends a UTF-8 text input event to the currently focused element and redraws.
    pub fn type_text(&mut self, text: &str) {
        self.window.handle_platform_event(
            &PlatformEvent::TextInput {
                window_id: WindowId::PRIMARY,
                text: text.to_string(),
            },
            &mut self.app,
        );
        self.draw();
    }

    /// Sends a key press + release event for a named key (`"enter"`, `"space"`, `"tab"`,
    /// `"backspace"`, `"delete"`, `"left"`, `"right"`, `"up"`, `"down"`, `"home"`, `"end"`,
    /// `"escape"`, or a single ASCII character) with `modifiers` and redraws.
    pub fn press_key(&mut self, key: &str, modifiers: Modifiers) {
        self.send_key(key, modifiers);
        self.draw();
    }

    /// Sends a press + release for each of `keys` in order, then redraws once, the way a burst
    /// of OS key events lands between two frames. [`Self::press_key`] redraws after every key,
    /// which hides handlers that read state from the last render.
    pub fn press_keys(&mut self, keys: &[&str], modifiers: Modifiers) {
        for key in keys {
            self.send_key(key, modifiers);
        }
        self.draw();
    }

    fn send_key(&mut self, key: &str, modifiers: Modifiers) {
        let (keycode, unicode) = key_name_to_keycode(key);
        for pressed in [true, false] {
            self.window.handle_platform_event(
                &PlatformEvent::Key {
                    window_id: WindowId::PRIMARY,
                    keycode,
                    physical_keycode: keycode,
                    unicode,
                    location: KeyLocation::Unspecified,
                    pressed,
                    echo: false,
                    modifiers,
                },
                &mut self.app,
            );
        }
    }

    /// Sends a mouse-wheel scroll event at `(x, y)` (in line units) and redraws.
    pub fn scroll_at(&mut self, x: f32, y: f32, delta_x: f32, delta_y: f32) {
        self.window.handle_platform_event(
            &PlatformEvent::PointerScroll {
                window_id: WindowId::PRIMARY,
                delta_x,
                delta_y,
                x,
                y,
                modifiers: Modifiers::empty(),
            },
            &mut self.app,
        );
        self.draw();
    }

    /// Advances scheduled UI timers (`cx.after` / `cx.every`) by `delta` and redraws.
    pub fn advance_timers(&mut self, delta: Duration) {
        self.app.advance_timers(delta);
        self.draw();
    }

    /// Drains foreground tasks and redraws.
    pub fn drain_tasks(&mut self) {
        self.draw();
    }

    /// Simulates an OS appearance change (`Light` / `Dark`) and redraws.
    pub fn set_appearance(&mut self, appearance: Appearance) {
        self.host.set_appearance(appearance);
        self.window.handle_platform_event(
            &PlatformEvent::AppearanceChanged { appearance },
            &mut self.app,
        );
        self.draw();
    }

    /// Simulates updated OS accessibility preferences (high contrast, reduce motion) and redraws.
    pub fn set_accessibility_preferences(&mut self, prefs: AccessibilityPreferences) {
        self.host.set_accessibility_preferences(prefs);
        self.window
            .set_os_preferences(self.window.appearance(), prefs);
        self.window.mark_dirty();
        self.draw();
    }

    pub fn clipboard(&self) -> String {
        self.app.clipboard()
    }

    pub fn set_clipboard(&self, text: &str) {
        self.app.set_clipboard(text);
    }

    pub fn opened_urls(&self) -> Vec<String> {
        self.host.opened_urls()
    }
}

fn key_name_to_keycode(name: &str) -> (u32, Option<char>) {
    let lower = name.to_ascii_lowercase();
    let kc = gedk_platform::key_name_to_keycode(&lower).unwrap_or(0);
    let unicode = match lower.as_str() {
        "space" | " " => Some(' '),
        other if other.chars().count() == 1 => other.chars().next(),
        _ => None,
    };
    (kc, unicode)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app::Context;
    use crate::element::IntoElement;
    use crate::elements::{TextInputState, button, checkbox, div, text_input};
    use crate::focus::FocusHandle;
    use crate::style::Styled;

    struct DemoForm {
        input: Entity<TextInputState>,
        agree: bool,
        submitted: String,
        chk_focus: FocusHandle,
        btn_focus: FocusHandle,
    }

    impl Render for DemoForm {
        fn render(&mut self, _win: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
            let toggle = cx.value_listener(|this: &mut Self, v: bool, _, cx| {
                this.agree = v;
                cx.notify();
            });
            let submit = cx.listener(|this: &mut Self, _: &crate::ClickEvent, _, cx| {
                this.submitted = format!("{}:{}", this.input.read(cx.app()).text(), this.agree);
                cx.notify();
            });
            div()
                .size_full()
                .flex_col()
                .gap(px(8.0))
                .p(px(12.0))
                .child(text_input(&self.input).w(px(200.0)))
                .child(
                    checkbox("agree", "Accept terms", self.agree)
                        .track_focus(&self.chk_focus)
                        .on_change(toggle),
                )
                .child(
                    button("go", "Submit")
                        .track_focus(&self.btn_focus)
                        .on_click(submit),
                )
                .child(format!("Result: {}", self.submitted))
        }
    }

    #[test]
    fn test_app_harness_drives_click_type_keyboard_timers_and_theme() {
        let mut harness = TestApp::open_window(420.0, 260.0, |app| {
            let input = app.new_entity(|cx| TextInputState::new(cx).a11y_label("Username"));
            app.new_entity(|cx| DemoForm {
                input,
                agree: false,
                submitted: String::new(),
                chk_focus: cx.focus_handle().tab_index(1),
                btn_focus: cx.focus_handle().tab_index(2),
            })
        });

        harness.assert_has_node(AccessibilityRole::TextField, "Username");
        harness.assert_has_node(AccessibilityRole::CheckBox, "Accept terms");
        harness.assert_has_node(AccessibilityRole::Button, "Submit");

        assert!(harness.click_by_name("Username"));
        harness.type_text("ada");
        assert!(harness.click_by_name("Accept terms"));
        assert!(harness.click_by_name("Submit"));
        harness.assert_has_text("Result: ada:true");

        harness.set_appearance(Appearance::Light);
        assert!(!harness.window().theme(harness.app()).is_dark);
    }
}
