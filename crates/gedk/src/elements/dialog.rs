//! Accessible modal dialog overlay (`dialog`, `Dialog`).
//!
//! Renders a centered modal dialog above a dimmed, click-blocking backdrop in a [`deferred`]
//! overlay layer. Automatically traps keyboard focus inside the dialog, makes background
//! elements inert to hit testing, focus traversal, and AccessKit, closes on Escape (or optional
//! backdrop click), restores keyboard focus to the opener on close, and publishes an AccessKit
//! `Dialog` node with `Modal` flag and `labelled_by` (plus optional `described_by`) relationships.

use std::hash::{DefaultHasher, Hash, Hasher};
use std::rc::Rc;

use gedk_platform::AccessibilityRole;

use crate::app::App;
use crate::color::rgba;
use crate::dispatch::{KeyDownEvent, MouseButton};
use crate::element::{AnyElement, Element, ElementId, GlobalElementId, IntoElement};
use crate::elements::{TextElement, deferred, div};
use crate::geometry::{Bounds, Pixels, Point, px};
use crate::layout::LayoutId;
use crate::scroll::ScrollHandle;
use crate::style::{FontWeight, Styled};
use crate::window::Window;

pub type DialogCloseHandler = Rc<dyn Fn(&mut Window, &mut App)>;

/// Modal dialog overlay element with title, optional description, body content, and action buttons.
pub struct Dialog {
    id: ElementId,
    open: bool,
    title: String,
    description: Option<String>,
    width: Pixels,
    close_on_backdrop_click: bool,
    content: Vec<AnyElement>,
    actions: Vec<AnyElement>,
    on_close: Option<DialogCloseHandler>,
}

/// Creates an accessible modal [`Dialog`] overlay controlled by `open`.
pub fn dialog(id: impl Into<ElementId>, open: bool) -> Dialog {
    Dialog {
        id: id.into(),
        open,
        title: "Dialog".to_string(),
        description: None,
        width: px(420.0),
        close_on_backdrop_click: true,
        content: Vec::new(),
        actions: Vec::new(),
        on_close: None,
    }
}

impl Dialog {
    /// Sets the dialog heading text, exposed as the dialog's `labelled_by` title node.
    pub fn title(mut self, title: impl Into<String>) -> Self {
        self.title = title.into();
        self
    }

    /// Sets optional descriptive text exposed via `described_by` on the `Dialog` node.
    pub fn description(mut self, description: impl Into<String>) -> Self {
        self.description = Some(description.into());
        self
    }

    /// Sets the maximum card width (default `420 px`).
    pub fn width(mut self, width: Pixels) -> Self {
        self.width = width;
        self
    }

    /// Controls whether clicking the dimmed backdrop invokes `on_close` (default `true`).
    pub fn close_on_backdrop_click(mut self, enabled: bool) -> Self {
        self.close_on_backdrop_click = enabled;
        self
    }

    /// Appends a body content element inside the dialog.
    pub fn content(mut self, child: impl IntoElement) -> Self {
        self.content.push(child.into_any_element());
        self
    }

    /// Appends an action control (such as a `button`) to the dialog's footer row.
    pub fn action(mut self, action: impl IntoElement) -> Self {
        self.actions.push(action.into_any_element());
        self
    }

    /// Registers the handler invoked when the user presses Escape or clicks the backdrop.
    pub fn on_close(mut self, f: impl Fn(&mut Window, &mut App) + 'static) -> Self {
        self.on_close = Some(Rc::new(f));
        self
    }
}

/// Per-dialog state kept across frames for its qualified element path.
struct DialogState {
    key: u64,
    body_scroll: ScrollHandle,
}

/// Returns the modal key and body [`ScrollHandle`] of the dialog whose element ID is on top of
/// the ID stack.
///
/// The state belongs to the dialog's [`GlobalElementId`], not its local [`ElementId`], so dialogs
/// that share a local ID under different parents get separate modal scopes, scroll offsets, focus
/// restoration, and accessibility keys.
fn dialog_state(window: &mut Window) -> (u64, ScrollHandle) {
    thread_local! {
        static NEXT: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
    }
    let state = window.keyed_state(&[], || {
        let serial = NEXT.with(|n| {
            let v = n.get();
            n.set(v + 1);
            v
        });
        let mut h = DefaultHasher::new();
        "modal-dialog".hash(&mut h);
        serial.hash(&mut h);
        DialogState {
            key: h.finish(),
            body_scroll: ScrollHandle::new(),
        }
    });
    (state.key, state.body_scroll.clone())
}

fn dialog_sub_key(base: u64, tag: &str) -> u64 {
    let mut h = DefaultHasher::new();
    base.hash(&mut h);
    tag.hash(&mut h);
    h.finish()
}

impl Element for Dialog {
    type RequestLayoutState = ();
    type PrepaintState = Option<AnyElement>;

    fn id(&self) -> Option<ElementId> {
        Some(self.id.clone())
    }

    fn request_layout(
        &mut self,
        _id: Option<&GlobalElementId>,
        window: &mut Window,
        _cx: &mut App,
    ) -> (LayoutId, ()) {
        let style = crate::style::Style {
            position: crate::style::Position::Absolute,
            ..Default::default()
        };
        (window.request_layout(&style, &[]), ())
    }

    fn prepaint(
        &mut self,
        _id: Option<&GlobalElementId>,
        _bounds: Bounds<Pixels>,
        _req: &mut (),
        window: &mut Window,
        cx: &mut App,
    ) -> Option<AnyElement> {
        if !self.open {
            return None;
        }

        let (key, body_scroll) = dialog_state(window);
        let container_focus = window.begin_modal_overlay(key);
        let theme = window.theme(cx);
        let vp = window.viewport_size();

        let title_key = dialog_sub_key(key, "title");
        let desc_key = dialog_sub_key(key, "description");
        let card_w = self.width.0.min((vp.width.0 - 32.0).max(200.0)).max(200.0);

        let title_el = div()
            .id(("dialog-title", key))
            .text_size(px(18.0))
            .font_weight(FontWeight::BOLD)
            .text_color(theme.text)
            .a11y_role(AccessibilityRole::StaticText)
            .a11y_key(title_key)
            .a11y_name(self.title.clone())
            .child(TextElement::new(self.title.clone()).decorative());

        let mut card = div()
            .id(("dialog-card", key))
            .w(px(card_w))
            .max_h(px((vp.height.0 - 48.0).max(120.0)))
            .flex()
            .flex_col()
            .gap(px(12.0))
            .p(px(20.0))
            .rounded(theme.radius_lg)
            .bg(theme.surface)
            .border_1()
            .border_color(if theme.high_contrast {
                theme.border_strong
            } else {
                theme.border
            })
            .shadow_lg()
            .text_color(theme.text)
            .occlude()
            .track_focus(&container_focus)
            .a11y_role(AccessibilityRole::Dialog)
            .a11y_modal(true)
            .a11y_name(self.title.clone())
            .a11y_labelled_by(title_key)
            .child(title_el);

        if let Some(ref desc) = self.description {
            card = card.a11y_described_by(desc_key).child(
                div()
                    .id(("dialog-desc", key))
                    .text_size(px(13.0))
                    .text_color(theme.text_muted)
                    .a11y_role(AccessibilityRole::StaticText)
                    .a11y_key(desc_key)
                    .a11y_name(desc.clone())
                    .child(TextElement::new(desc.clone()).decorative()),
            );
        }

        // Escape in Bubble phase so nested Select/Menu overlays inside the dialog handle Escape
        // first before closing the dialog itself.
        if let Some(ref on_close) = self.on_close {
            let close_esc = Rc::clone(on_close);
            card = card.on_key_down(move |ev: &KeyDownEvent, win, app| {
                if ev.keystroke.key == "escape" && !ev.is_held {
                    close_esc(win, app);
                    win.stop_propagation();
                }
            });
        }

        // Prevent clicks inside the dialog card from bubbling onto the backdrop.
        card = card.on_mouse_down(MouseButton::Left, |_, win, _| {
            win.stop_propagation();
        });

        let body_items = std::mem::take(&mut self.content);
        if !body_items.is_empty() {
            card = card.child(
                div()
                    .id(("dialog-body", key))
                    .flex()
                    .flex_col()
                    .gap(px(10.0))
                    .overflow_y_scroll()
                    .track_scroll(&body_scroll)
                    .children(body_items),
            );
        }

        let action_items = std::mem::take(&mut self.actions);
        if !action_items.is_empty() {
            card = card.child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .justify_end()
                    .flex_wrap()
                    .gap(px(8.0))
                    .pt(px(6.0))
                    .children(action_items),
            );
        }

        let scrim_color = if theme.is_dark {
            rgba(0x00000099)
        } else {
            rgba(0x0f172a66)
        };
        let mut scrim = div()
            .id(("dialog-scrim", key))
            .absolute()
            .inset_0()
            .w(vp.width)
            .h(vp.height)
            .flex()
            .items_center()
            .justify_center()
            .bg(scrim_color)
            .occlude()
            .child(card);

        if self.close_on_backdrop_click
            && let Some(ref on_close) = self.on_close
        {
            let close_bd = Rc::clone(on_close);
            scrim = scrim.on_mouse_down(MouseButton::Left, move |_, win, app| {
                close_bd(win, app);
                win.stop_propagation();
            });
        }

        let mut overlay = deferred(scrim).with_priority(50).into_any_element();
        let lid = overlay.request_layout(window, cx);
        window.compute_sublayout(lid, vp);
        overlay.prepaint_with_origin(Point::ZERO, window, cx);
        window.end_modal_overlay();
        Some(overlay)
    }

    fn paint(
        &mut self,
        _id: Option<&GlobalElementId>,
        _bounds: Bounds<Pixels>,
        _req: &mut (),
        prepaint: &mut Option<AnyElement>,
        window: &mut Window,
        cx: &mut App,
    ) {
        if let Some(overlay) = prepaint {
            overlay.paint(window, cx);
        }
    }
}

#[cfg(test)]
mod tests {
    use gedk_platform::{AccessibilityRole, Modifiers};

    use super::*;
    use crate::app::Context;
    use crate::element::Render;
    use crate::elements::{TooltipExt, button, div};
    use crate::focus::FocusHandle;
    use crate::testing::TestApp;

    struct DialogView {
        open: bool,
        confirmed: bool,
        bg_clicks: u32,
        btn_other: FocusHandle,
        btn_open: FocusHandle,
        btn_cancel: FocusHandle,
        btn_confirm: FocusHandle,
    }

    impl Render for DialogView {
        fn render(&mut self, _win: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
            let on_other = cx.listener(|this: &mut Self, _: &crate::ClickEvent, _, cx| {
                this.bg_clicks += 1;
                cx.notify();
            });
            let on_open = cx.listener(|this: &mut Self, _: &crate::ClickEvent, _, cx| {
                this.open = true;
                cx.notify();
            });
            let on_close = cx.handler(|this: &mut Self, _, cx| {
                this.open = false;
                cx.notify();
            });
            let on_cancel = cx.listener(|this: &mut Self, _: &crate::ClickEvent, _, cx| {
                this.open = false;
                cx.notify();
            });
            let on_confirm = cx.listener(|this: &mut Self, _: &crate::ClickEvent, _, cx| {
                this.confirmed = true;
                this.open = false;
                cx.notify();
            });

            div()
                .size_full()
                .flex()
                .flex_col()
                .gap(px(12.0))
                .p(px(20.0))
                .child(
                    button("bg-btn", "Background Action")
                        .track_focus(&self.btn_other)
                        .on_click(on_other),
                )
                .child(
                    button("open-btn", "Delete Project…")
                        .danger()
                        .track_focus(&self.btn_open)
                        .on_click(on_open),
                )
                .child(
                    dialog("confirm-delete", self.open)
                        .title("Delete Project?")
                        .description("All local files will be permanently removed.")
                        .content("Are you sure you want to continue?")
                        .action(
                            button("cancel", "Cancel")
                                .secondary()
                                .track_focus(&self.btn_cancel)
                                .on_click(on_cancel),
                        )
                        .action(
                            button("confirm", "Delete")
                                .danger()
                                .track_focus(&self.btn_confirm)
                                .on_click(on_confirm),
                        )
                        .on_close(on_close),
                )
        }
    }

    #[test]
    fn modal_dialog_traps_focus_inerts_background_closes_on_escape_and_restores_focus() {
        let mut harness = TestApp::open_window(600.0, 400.0, |app| {
            app.new_entity(|cx| DialogView {
                open: false,
                confirmed: false,
                bg_clicks: 0,
                btn_other: cx.focus_handle().tab_index(0),
                btn_open: cx.focus_handle().tab_index(1),
                btn_cancel: cx.focus_handle().tab_index(0),
                btn_confirm: cx.focus_handle().tab_index(1),
            })
        });

        let bg_center = harness.find_by_name("Background Action").unwrap().center();

        // Tab twice to reach "Delete Project…" and press Enter to open modal.
        harness.press_key("tab", Modifiers::empty());
        harness.press_key("tab", Modifiers::empty());
        assert_eq!(
            harness.focused_node().and_then(|n| n.name),
            Some("Delete Project…".to_string())
        );

        harness.press_key("enter", Modifiers::empty());
        assert!(harness.read_root().open);

        // Background nodes are inert (absent from a11y tree); Dialog node has modal + labelled_by + described_by.
        assert!(
            harness.find_by_name("Background Action").is_none(),
            "background controls should be inert while modal is open"
        );
        let dialogs = harness.find_by_role(AccessibilityRole::Dialog);
        assert_eq!(dialogs.len(), 1);
        let dlg = &dialogs[0];
        assert!(dlg.modal, "Dialog must expose modal=true");
        assert_eq!(dlg.name.as_deref(), Some("Delete Project?"));
        let title_node = harness
            .find_by_name("Delete Project?")
            .and_then(|_| {
                harness.nodes().into_iter().find(|n| {
                    n.role == AccessibilityRole::StaticText
                        && n.name.as_deref() == Some("Delete Project?")
                })
            })
            .expect("dialog title node");
        assert!(
            dlg.labelled_by.contains(&title_node.key),
            "Dialog must be labelled_by its title node"
        );
        let desc_node = harness
            .nodes()
            .into_iter()
            .find(|n| {
                n.role == AccessibilityRole::StaticText
                    && n.name.as_deref() == Some("All local files will be permanently removed.")
            })
            .expect("dialog description node");
        assert!(dlg.described_by.contains(&desc_node.key));

        // Focus moved automatically inside dialog to first focusable action ("Cancel").
        assert_eq!(
            harness.focused_node().and_then(|n| n.name),
            Some("Cancel".to_string())
        );

        // Tab cycles strictly between "Cancel" and "Delete" (focus trapped inside modal!).
        harness.press_key("tab", Modifiers::empty());
        assert_eq!(
            harness.focused_node().and_then(|n| n.name),
            Some("Delete".to_string())
        );
        harness.press_key("tab", Modifiers::empty());
        assert_eq!(
            harness.focused_node().and_then(|n| n.name),
            Some("Cancel".to_string())
        );
        harness.press_key("tab", Modifiers::SHIFT);
        assert_eq!(
            harness.focused_node().and_then(|n| n.name),
            Some("Delete".to_string())
        );

        // Escape closes modal and restores focus to "Delete Project…" opener!
        harness.press_key("escape", Modifiers::empty());
        assert!(!harness.read_root().open);
        assert!(harness.find_by_role(AccessibilityRole::Dialog).is_empty());
        assert_eq!(
            harness.focused_node().and_then(|n| n.name),
            Some("Delete Project…".to_string()),
            "Escape should restore focus to dialog opener"
        );

        // Re-open, verify clicking background position cannot trigger Background Action (it closes backdrop instead).
        harness.press_key("enter", Modifiers::empty());
        assert!(harness.read_root().open);
        harness.click_at(bg_center.0, bg_center.1);
        assert_eq!(
            harness.read_root().bg_clicks,
            0,
            "clicks behind modal must not reach background controls"
        );
        assert!(!harness.read_root().open);
        assert_eq!(
            harness.focused_node().and_then(|n| n.name),
            Some("Delete Project…".to_string()),
            "closing via backdrop click should also restore focus to opener"
        );

        // Re-open and confirm via Enter on "Delete" button.
        harness.press_key("enter", Modifiers::empty());
        harness.press_key("tab", Modifiers::empty());
        harness.press_key("enter", Modifiers::empty());
        assert!(harness.read_root().confirmed);
        assert!(!harness.read_root().open);
        assert_eq!(
            harness.focused_node().and_then(|n| n.name),
            Some("Delete Project…".to_string())
        );
    }

    /// An open dialog followed by a background button prepainted after it.
    struct ModalOrderView {
        open: bool,
        outside_clicks: u32,
    }

    impl Render for ModalOrderView {
        fn render(&mut self, _win: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
            let on_outside = cx.listener(|this: &mut Self, _: &crate::ClickEvent, _, cx| {
                this.outside_clicks += 1;
                cx.notify();
            });
            div()
                .size_full()
                .flex()
                .flex_col()
                .child(
                    dialog("modal", self.open)
                        .title("Modal")
                        .close_on_backdrop_click(false)
                        .action(button("inside", "Inside")),
                )
                .child(button("outside", "Outside").on_click(on_outside))
        }
    }

    #[test]
    fn dialog_inerts_background_prepainted_after_it() {
        let mut harness = TestApp::open_window(500.0, 400.0, |app| {
            app.new_entity(|_| ModalOrderView {
                open: false,
                outside_clicks: 0,
            })
        });
        let (ox, oy) = harness.find_by_name("Outside").unwrap().center();
        harness.update_root(|this, cx| {
            this.open = true;
            cx.notify();
        });

        assert!(
            harness.find_by_name("Outside").is_none(),
            "background after the dialog must leave the accessibility tree"
        );
        assert!(
            harness
                .window()
                .hit_test(Point::new(px(ox), px(oy)))
                .ids
                .len()
                == 1,
            "only the scrim may be hit behind the dialog"
        );
        for _ in 0..3 {
            assert_eq!(
                harness.focused_node().and_then(|n| n.name).as_deref(),
                Some("Inside")
            );
            harness.press_key("tab", Modifiers::empty());
        }
        harness.press_key("enter", Modifiers::empty());
        harness.click_at(ox, oy);
        assert_eq!(harness.read_root().outside_clicks, 0);
    }

    /// Background openers, a first dialog, and a second dialog nested in the first's content.
    struct StackedView {
        first_open: bool,
        second_open: bool,
        first_clicks: u32,
    }

    impl Render for StackedView {
        fn render(&mut self, _win: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
            let open_first = cx.listener(|this: &mut Self, _: &crate::ClickEvent, _, cx| {
                this.first_open = true;
                cx.notify();
            });
            let open_second = cx.listener(|this: &mut Self, _: &crate::ClickEvent, _, cx| {
                this.second_open = true;
                cx.notify();
            });
            let first_other = cx.listener(|this: &mut Self, _: &crate::ClickEvent, _, cx| {
                this.first_clicks += 1;
                cx.notify();
            });
            let close_first = cx.handler(|this: &mut Self, _, cx| {
                this.first_open = false;
                cx.notify();
            });
            let close_second = cx.handler(|this: &mut Self, _, cx| {
                this.second_open = false;
                cx.notify();
            });
            div()
                .size_full()
                .flex()
                .flex_col()
                .child(button("bg-other", "Background other"))
                .child(button("open-first", "Open first").on_click(open_first))
                .child(
                    dialog("first", self.first_open)
                        .title("First")
                        .content(
                            dialog("second", self.second_open)
                                .title("Second")
                                .close_on_backdrop_click(false)
                                .action(button("second-only", "Second only"))
                                .on_close(close_second),
                        )
                        .action(button("first-other", "First other").on_click(first_other))
                        .action(button("open-second", "Open second").on_click(open_second))
                        .on_close(close_first),
                )
        }
    }

    #[test]
    fn stacked_dialogs_leave_only_the_topmost_interactive_and_restore_focus_in_turn() {
        let mut harness = TestApp::open_window(600.0, 400.0, |app| {
            app.new_entity(|_| StackedView {
                first_open: false,
                second_open: false,
                first_clicks: 0,
            })
        });
        let focused = |h: &TestApp<StackedView>| h.focused_node().and_then(|n| n.name);

        harness.press_key("tab", Modifiers::empty());
        harness.press_key("tab", Modifiers::empty());
        harness.press_key("enter", Modifiers::empty());
        assert_eq!(focused(&harness).as_deref(), Some("First other"));
        let (fx, fy) = harness.find_by_name("First other").unwrap().center();
        harness.press_key("tab", Modifiers::empty());
        harness.press_key("enter", Modifiers::empty());
        assert!(harness.read_root().second_open);

        let dialogs = harness.find_by_role(AccessibilityRole::Dialog);
        assert_eq!(dialogs.len(), 1);
        assert_eq!(dialogs[0].name.as_deref(), Some("Second"));
        assert!(harness.find_by_name("First other").is_none());
        assert!(harness.find_by_name("Open second").is_none());
        for _ in 0..3 {
            assert_eq!(focused(&harness).as_deref(), Some("Second only"));
            harness.press_key("tab", Modifiers::empty());
        }
        harness.click_at(fx, fy);
        assert_eq!(harness.read_root().first_clicks, 0);

        // Each Escape closes the topmost dialog and returns focus to the control that opened it.
        harness.press_key("escape", Modifiers::empty());
        assert!(!harness.read_root().second_open && harness.read_root().first_open);
        assert_eq!(focused(&harness).as_deref(), Some("Open second"));
        assert!(harness.find_by_name("First other").is_some());
        harness.press_key("escape", Modifiers::empty());
        assert!(!harness.read_root().first_open);
        assert_eq!(focused(&harness).as_deref(), Some("Open first"));
    }

    struct SiblingDialogsView;

    impl Render for SiblingDialogsView {
        fn render(&mut self, _win: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
            div()
                .size_full()
                .child(
                    dialog("back", true)
                        .title("Back")
                        .action(button("back-btn", "Back action")),
                )
                .child(
                    dialog("front", true)
                        .title("Front")
                        .action(button("front-btn", "Front action")),
                )
        }
    }

    #[test]
    fn later_sibling_dialog_is_the_interactive_one() {
        let harness =
            TestApp::open_window(500.0, 400.0, |app| app.new_entity(|_| SiblingDialogsView));
        let dialogs = harness.find_by_role(AccessibilityRole::Dialog);
        assert_eq!(dialogs.len(), 1);
        assert_eq!(dialogs[0].name.as_deref(), Some("Front"));
        assert!(harness.find_by_name("Back action").is_none());
        assert_eq!(
            harness.focused_node().and_then(|n| n.name).as_deref(),
            Some("Front action")
        );
    }

    /// A select or menu inside a dialog, optionally followed by a dialog control that its popup
    /// covers.
    struct NestedPopupView {
        menu: bool,
        covered: bool,
        selected: Option<usize>,
        menu_clicks: u32,
        action_clicks: u32,
    }

    impl Render for NestedPopupView {
        fn render(&mut self, _win: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
            let entity = cx.entity().clone();
            let nested = if self.menu {
                let entity = entity.clone();
                crate::elements::menu_button("menu", "Menu trigger")
                    .item(crate::elements::MenuItem::action(
                        "Do something",
                        move |_, cx| {
                            entity.update(cx, |this, cx| {
                                this.menu_clicks += 1;
                                cx.notify();
                            });
                        },
                    ))
                    .item(crate::elements::MenuItem::action("Do more", |_, _| {}))
                    .into_any_element()
            } else {
                let entity = entity.clone();
                crate::elements::select("choice", self.selected)
                    .label("Choice")
                    .options(["Apple", "Banana", "Cherry"])
                    .on_change(move |idx, _, cx| {
                        entity.update(cx, |this, cx| {
                            this.selected = Some(idx);
                            cx.notify();
                        });
                    })
                    .into_any_element()
            };
            let on_action = cx.listener(|this: &mut Self, _: &crate::ClickEvent, _, cx| {
                this.action_clicks += 1;
                cx.notify();
            });
            let mut modal = dialog("nested-popup", true).title("Modal").content(nested);
            if self.covered {
                modal = modal.content(button("covered", "Covered action").on_click(on_action));
            }
            div().size_full().child(modal)
        }
    }

    /// Returns the center of the intersection of `a` and `b`, if they overlap.
    fn overlap_center(a: Bounds<Pixels>, b: Bounds<Pixels>) -> Option<(f32, f32)> {
        let left = a.origin.x.0.max(b.origin.x.0);
        let top = a.origin.y.0.max(b.origin.y.0);
        let right = (a.origin.x.0 + a.size.width.0).min(b.origin.x.0 + b.size.width.0);
        let bottom = (a.origin.y.0 + a.size.height.0).min(b.origin.y.0 + b.size.height.0);
        (left < right && top < bottom).then_some(((left + right) * 0.5, (top + bottom) * 0.5))
    }

    fn open_nested_popup(
        menu: bool,
        covered: bool,
    ) -> (TestApp<NestedPopupView>, crate::testing::TestNode) {
        let mut harness = TestApp::open_window(500.0, 400.0, |app| {
            app.new_entity(|_| NestedPopupView {
                menu,
                covered,
                selected: Some(0),
                menu_clicks: 0,
                action_clicks: 0,
            })
        });
        let card = harness.find_by_role(AccessibilityRole::Dialog)[0]
            .bounds
            .to_rect();
        let primitives_closed = harness.window().scene().primitive_count();

        if menu {
            harness.click_by_name("Menu trigger");
        } else {
            // The select is the dialog's first tab stop.
            harness.press_key("enter", Modifiers::empty());
        }
        let role = if menu {
            AccessibilityRole::Menu
        } else {
            AccessibilityRole::ListBox
        };
        let popup = harness
            .find_by_role(role)
            .into_iter()
            .next()
            .expect("open popup accessibility node");

        let scene = harness.window().scene();
        assert!(
            scene.primitive_count() > primitives_closed,
            "opening the popup must add primitives ({primitives_closed} before)"
        );
        let quads = scene.quads();
        let panel = quads
            .iter()
            .position(|q| q.bounds == popup.bounds.to_rect())
            .expect("popup panel quad painted");
        let card_quad = quads
            .iter()
            .position(|q| q.bounds == card)
            .expect("dialog card quad painted");
        // Same-order quads draw in array order.
        assert!(
            (quads[panel].order, panel) > (quads[card_quad].order, card_quad),
            "the popup must paint above its dialog"
        );
        (harness, popup)
    }

    #[test]
    fn select_popup_inside_dialog_paints_above_dialog_and_takes_clicks() {
        let (mut harness, popup) = open_nested_popup(false, true);
        let control = harness.find_by_name("Covered action").unwrap();
        let option = harness.find_by_name("Banana").expect("Banana option node");
        let (ox, oy) = option.center();
        assert!(popup.bounds.contains(Point::new(px(ox), px(oy))));
        let (x, y) = overlap_center(option.bounds, control.bounds)
            .expect("the Banana option must cover the later control");

        harness.click_at(x, y);
        assert_eq!(harness.read_root().selected, Some(1));
        assert_eq!(
            harness.read_root().action_clicks,
            0,
            "the control under the popup must not receive the click"
        );
        assert!(harness.find_by_role(AccessibilityRole::ListBox).is_empty());
        assert_eq!(harness.find_by_role(AccessibilityRole::Dialog).len(), 1);
    }

    #[test]
    fn menu_popup_inside_dialog_paints_above_dialog_and_takes_clicks() {
        let (mut harness, _popup) = open_nested_popup(true, true);
        let control = harness.find_by_name("Covered action").unwrap();
        let item = harness
            .find_by_name("Do something")
            .expect("menu item node");
        let (x, y) = overlap_center(item.bounds, control.bounds)
            .expect("the menu item must cover the later control");

        harness.click_at(x, y);
        assert_eq!(harness.read_root().menu_clicks, 1);
        assert_eq!(
            harness.read_root().action_clicks,
            0,
            "the control under the menu must not receive the click"
        );
        assert!(harness.find_by_role(AccessibilityRole::Menu).is_empty());
        assert_eq!(harness.find_by_role(AccessibilityRole::Dialog).len(), 1);
    }

    /// With nothing below it, the popup hangs outside the dialog's scrolling body, so its rows
    /// lie outside the body's clip. They paint there and must take clicks there too.
    #[test]
    fn popup_rows_outside_the_scrolling_dialog_body_take_clicks() {
        let (mut harness, popup) = open_nested_popup(false, false);
        let (x, y) = harness
            .find_by_name("Cherry")
            .expect("Cherry option")
            .center();
        assert!(popup.bounds.contains(Point::new(px(x), px(y))));
        harness.click_at(x, y);
        assert_eq!(harness.read_root().selected, Some(2));
        assert!(harness.find_by_role(AccessibilityRole::ListBox).is_empty());
        assert_eq!(harness.find_by_role(AccessibilityRole::Dialog).len(), 1);

        let (mut harness, _popup) = open_nested_popup(true, false);
        let (x, y) = harness
            .find_by_name("Do something")
            .expect("menu item")
            .center();
        harness.click_at(x, y);
        assert_eq!(harness.read_root().menu_clicks, 1);
        assert!(harness.find_by_role(AccessibilityRole::Menu).is_empty());
        assert_eq!(harness.find_by_role(AccessibilityRole::Dialog).len(), 1);
    }

    /// A background control that captures the pointer on press, beside a dialog it does not own.
    struct CaptureView {
        open: bool,
        cancels: u32,
        moves: u32,
        releases: u32,
        hover_exits: u32,
    }

    impl Render for CaptureView {
        fn render(&mut self, _win: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
            let entity = cx.entity().clone();
            let on_down =
                move |_: &crate::dispatch::MouseDownEvent, win: &mut Window, _: &mut App| {
                    let entity = entity.clone();
                    win.capture_pointer_with_on_cancel(move |_, cx| {
                        entity.update(cx, |this, cx| {
                            this.cancels += 1;
                            cx.notify();
                        });
                    });
                };
            let on_move = cx.listener(|this: &mut Self, _: &crate::MouseMoveEvent, _, cx| {
                this.moves += 1;
                cx.notify();
            });
            let on_up = cx.listener(|this: &mut Self, _: &crate::MouseUpEvent, _, cx| {
                this.releases += 1;
                cx.notify();
            });
            let entity = cx.entity().clone();
            let on_hover = move |hovered: bool, _: &mut Window, cx: &mut App| {
                if !hovered {
                    entity.update(cx, |this, cx| {
                        this.hover_exits += 1;
                        cx.notify();
                    });
                }
            };
            div()
                .size_full()
                .child(
                    div()
                        .id("drag")
                        .w(px(100.0))
                        .h(px(50.0))
                        .on_mouse_down(MouseButton::Left, on_down)
                        .on_mouse_move(on_move)
                        .on_mouse_up(MouseButton::Left, on_up)
                        .on_hover(on_hover),
                )
                .child(
                    dialog("capture-modal", self.open)
                        .title("Modal")
                        .action(button("close", "Close")),
                )
        }
    }

    #[test]
    fn opening_a_modal_cancels_background_pointer_capture_and_hover() {
        let mut harness = TestApp::open_window(500.0, 400.0, |app| {
            app.new_entity(|_| CaptureView {
                open: false,
                cancels: 0,
                moves: 0,
                releases: 0,
                hover_exits: 0,
            })
        });
        harness.press_mouse_at(25.0, 25.0);
        assert!(harness.window().captured_pointer_element().is_some());

        harness.update_root(|this, cx| {
            this.open = true;
            cx.notify();
        });
        assert!(harness.window().captured_pointer_element().is_none());
        assert_eq!(
            harness.read_root().cancels,
            1,
            "capture owner must be cancelled"
        );
        assert_eq!(harness.read_root().hover_exits, 1, "hover must exit");

        let moves = harness.read_root().moves;
        harness.move_mouse(300.0, 250.0);
        harness.release_mouse_at(300.0, 250.0);
        assert_eq!(harness.read_root().moves, moves);
        assert_eq!(harness.read_root().releases, 0);
        assert_eq!(harness.read_root().cancels, 1);
        assert!(harness.read_root().open);
    }

    /// A background menu and tooltip target, and a dialog that opens over them.
    struct BackgroundOverlayView {
        open: bool,
        menu_clicks: u32,
    }

    impl Render for BackgroundOverlayView {
        fn render(&mut self, _win: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
            let entity = cx.entity().clone();
            let on_action = move |_: &mut Window, cx: &mut App| {
                entity.update(cx, |this, cx| {
                    this.menu_clicks += 1;
                    cx.notify();
                });
            };
            let close = cx.handler(|this: &mut Self, _, cx| {
                this.open = false;
                cx.notify();
            });
            div()
                .size_full()
                .flex()
                .flex_col()
                .items_start()
                .p(px(80.0))
                .child(
                    crate::elements::menu_button("bg-menu", "Menu trigger").item(
                        crate::elements::MenuItem::action("Background action", on_action),
                    ),
                )
                .child(
                    button("tip", "Target")
                        .tooltip("Background tip")
                        .tooltip_delay(std::time::Duration::ZERO),
                )
                .child(
                    dialog("over", self.open)
                        .title("Modal")
                        .action(button("close", "Close"))
                        .on_close(close),
                )
        }
    }

    fn open_background_overlay_view() -> TestApp<BackgroundOverlayView> {
        TestApp::open_window(500.0, 400.0, |app| {
            app.new_entity(|_| BackgroundOverlayView {
                open: false,
                menu_clicks: 0,
            })
        })
    }

    /// Opens the dialog over the open background popup with accessibility role `role`, checks
    /// that the popup paints neither in that frame nor the next, then closes the dialog.
    fn open_and_close_modal_over_popup(
        harness: &mut TestApp<BackgroundOverlayView>,
        role: AccessibilityRole,
    ) {
        let popup = harness.find_by_role(role)[0].bounds.to_rect();
        harness.update_root(|this, cx| {
            this.open = true;
            cx.notify();
        });
        for frame in ["opening", "next"] {
            assert!(
                !harness
                    .window()
                    .scene()
                    .quads()
                    .iter()
                    .any(|q| q.bounds == popup),
                "the inert background {role:?} must not paint over the modal ({frame} frame)"
            );
            assert!(harness.find_by_role(role).is_empty());
            harness.force_draw();
        }
        harness.press_key("escape", Modifiers::empty());
        assert!(!harness.read_root().open);
    }

    #[test]
    fn opening_a_modal_closes_a_background_menu() {
        let mut harness = open_background_overlay_view();
        harness.click_by_name("Menu trigger");
        open_and_close_modal_over_popup(&mut harness, AccessibilityRole::Menu);
        assert!(
            harness.find_by_role(AccessibilityRole::Menu).is_empty(),
            "the menu must have closed, not reappear with the dialog gone"
        );
        assert_eq!(
            harness.focused_node().and_then(|n| n.name).as_deref(),
            Some("Menu trigger"),
            "focus returns to the menu's opener"
        );
        assert_eq!(harness.read_root().menu_clicks, 0);
    }

    #[test]
    fn opening_a_modal_hides_a_background_tooltip() {
        let mut harness = open_background_overlay_view();
        let (x, y) = harness.find_by_name("Target").unwrap().center();
        harness.move_mouse(x, y);
        open_and_close_modal_over_popup(&mut harness, AccessibilityRole::Tooltip);
        assert!(
            harness.find_by_role(AccessibilityRole::Tooltip).is_empty(),
            "the tooltip must have hidden, not reappear with the dialog gone"
        );
    }

    /// Two dialogs that share the local ID `"dialog"` under differently keyed parents. With
    /// `menu`, the lower one holds a controlled open menu, which the upper one leaves inert.
    struct SameIdDialogsView {
        menu: bool,
        upper_open: bool,
        menu_closes: Rc<std::cell::Cell<u32>>,
    }

    impl Render for SameIdDialogsView {
        fn render(&mut self, _win: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
            let closes = Rc::clone(&self.menu_closes);
            let close_upper = cx.listener(|this: &mut Self, _: &crate::ClickEvent, _, cx| {
                this.upper_open = false;
                cx.notify();
            });
            let mut lower = dialog("dialog", true).title("Lower");
            if self.menu {
                lower = lower.content(
                    crate::elements::menu("menu")
                        .open(true)
                        .item(crate::elements::MenuItem::action("Hidden", |_, _| {}))
                        .on_close(move |_, _| closes.set(closes.get() + 1)),
                );
            }
            div()
                .size_full()
                .child(
                    div().id("parent1").child(
                        lower
                            .action(button("lower-one", "Lower one"))
                            .action(button("lower-two", "Lower two")),
                    ),
                )
                .child(
                    div().id("parent2").child(
                        dialog("dialog", self.upper_open)
                            .title("Upper")
                            .action(button("upper-one", "Upper one"))
                            .action(button("upper-two", "Upper two").on_click(close_upper)),
                    ),
                )
        }
    }

    fn open_same_id_dialogs(menu: bool) -> TestApp<SameIdDialogsView> {
        TestApp::open_window(600.0, 400.0, |app| {
            app.new_entity(|_| SameIdDialogsView {
                menu,
                upper_open: true,
                menu_closes: Rc::new(std::cell::Cell::new(0)),
            })
        })
    }

    #[test]
    fn same_id_dialogs_under_distinct_parents_keep_separate_modal_state() {
        let mut harness = open_same_id_dialogs(true);
        for _ in 0..6 {
            harness.draw();
        }
        assert_eq!(
            harness.read_root().menu_closes.get(),
            1,
            "the inert menu under the upper dialog closes once"
        );
        assert!(
            !harness.window().needs_redraw(harness.app()),
            "idle frames must settle"
        );
        harness.press_key("tab", Modifiers::empty());
        assert_eq!(
            harness.focused_node().and_then(|n| n.name).as_deref(),
            Some("Upper two"),
            "focus stays in the upper dialog across idle frames"
        );
    }

    #[test]
    fn same_id_dialogs_restore_focus_and_label_their_own_titles() {
        let mut harness = open_same_id_dialogs(false);
        let title_of = |h: &TestApp<SameIdDialogsView>, name: &str| {
            let dialogs = h.find_by_role(AccessibilityRole::Dialog);
            assert_eq!(dialogs.len(), 1);
            assert_eq!(dialogs[0].name.as_deref(), Some(name));
            let title = h
                .nodes()
                .into_iter()
                .find(|n| {
                    n.role == AccessibilityRole::StaticText && n.name.as_deref() == Some(name)
                })
                .expect("dialog title node");
            assert_eq!(dialogs[0].labelled_by, vec![title.key]);
            title.key
        };
        let upper_title = title_of(&harness, "Upper");

        harness.update_root(|this, cx| {
            this.upper_open = false;
            cx.notify();
        });
        harness.click_by_name("Lower two");
        let lower_title = title_of(&harness, "Lower");
        assert_ne!(upper_title, lower_title, "each dialog keys its own title");

        harness.update_root(|this, cx| {
            this.upper_open = true;
            cx.notify();
        });
        assert_eq!(
            harness.focused_node().and_then(|n| n.name).as_deref(),
            Some("Upper one")
        );
        harness.click_by_name("Upper two");
        assert_eq!(
            harness.focused_node().and_then(|n| n.name).as_deref(),
            Some("Lower two"),
            "closing the upper dialog restores focus inside the lower one"
        );
    }

    struct TallDialogView {
        open: bool,
    }

    impl Render for TallDialogView {
        fn render(&mut self, _win: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
            let mut d = dialog("tall", self.open)
                .title("Tall dialog")
                .action(button("close", "Close"));
            for i in 0usize..20 {
                d = d.content(
                    div()
                        .h(px(40.0))
                        .flex_shrink_0()
                        .child(button(("row", i), format!("Row {i}"))),
                );
            }
            div().size_full().child(d)
        }
    }

    #[test]
    fn tall_dialog_body_scrolls_to_reveal_keyboard_focus() {
        let mut harness = TestApp::open_window(600.0, 400.0, |app| {
            app.new_entity(|_| TallDialogView { open: true })
        });
        let dlg = harness.find_by_name("Tall dialog").unwrap().bounds;
        let close_btn = harness.find_by_name("Close").unwrap().bounds;
        let row19_before = harness.find_by_name("Row 19").unwrap().bounds;
        assert!(
            row19_before.origin.y.0 >= dlg.origin.y.0 + dlg.size.height.0,
            "Row 19 should start clipped below the dialog viewport ({row19_before:?} vs {dlg:?})"
        );

        // Tabbing down through the rows scrolls the dialog body so Row 19 is visible above the
        // footer actions and within the dialog card.
        for _ in 0..19 {
            harness.press_key("tab", Modifiers::empty());
        }
        let focused = harness.focused_node().expect("Row 19 focused");
        assert_eq!(focused.name.as_deref(), Some("Row 19"));
        assert!(
            focused.bounds.origin.y.0 >= dlg.origin.y.0
                && focused.bounds.origin.y.0 + focused.bounds.size.height.0
                    <= close_btn.origin.y.0 + 0.5,
            "Row 19 ({:?}) must be scrolled into view inside dialog ({dlg:?}) above footer ({close_btn:?})",
            focused.bounds
        );

        // Tab to Close (outside the body scroller): Row 19 stays where it was scrolled.
        harness.press_key("tab", Modifiers::empty());
        assert_eq!(
            harness.focused_node().and_then(|n| n.name).as_deref(),
            Some("Close")
        );
        let row19_while_on_close = harness.find_by_name("Row 19").unwrap().bounds;
        assert!(
            (row19_while_on_close.origin.y.0 - focused.bounds.origin.y.0).abs() < 0.5,
            "focusing footer action outside body scroller must not reset body scroll"
        );

        // Wrapping back to Row 0 scrolls the body back up to reveal Row 0.
        harness.press_key("tab", Modifiers::empty());
        let row0 = harness.focused_node().expect("Row 0 focused");
        assert_eq!(row0.name.as_deref(), Some("Row 0"));
        assert!(
            row0.bounds.origin.y.0 >= dlg.origin.y.0
                && row0.bounds.origin.y.0 + row0.bounds.size.height.0 <= close_btn.origin.y.0 + 0.5,
            "Row 0 ({:?}) must scroll back into view on wrap",
            row0.bounds
        );

        // A burst of 19 Tabs without intermediate redraws also lands with Row 19 in view.
        harness.press_keys(&["tab"; 19], Modifiers::empty());
        let burst = harness.focused_node().expect("Row 19 after burst");
        assert_eq!(burst.name.as_deref(), Some("Row 19"));
        assert!(
            burst.bounds.origin.y.0 >= dlg.origin.y.0
                && burst.bounds.origin.y.0 + burst.bounds.size.height.0
                    <= close_btn.origin.y.0 + 0.5,
            "Row 19 ({:?}) must be visible after burst Tab traversal",
            burst.bounds
        );

        // Manual wheel scroll away while Row 19 keeps focus must not snap back on idle redraw.
        let wheel_x = dlg.origin.x.0 + 40.0;
        let wheel_y = dlg.origin.y.0 + 100.0;
        harness.scroll_at(wheel_x, wheel_y, 0.0, 20.0);
        let after_wheel = harness.find_by_name("Row 19").unwrap().bounds.origin.y.0;
        assert!(
            after_wheel > burst.bounds.origin.y.0 + 10.0,
            "wheel scroll up should move Row 19 back down"
        );
        harness.force_draw();
        let after_idle = harness.find_by_name("Row 19").unwrap().bounds.origin.y.0;
        assert!(
            (after_idle - after_wheel).abs() < 0.5,
            "idle redraw must not fight manual wheel scrolling"
        );

        // Closing and reopening the dialog resets its internal body ScrollHandle to the top.
        harness.update_root(|this, cx| {
            this.open = false;
            cx.notify();
        });
        harness.update_root(|this, cx| {
            this.open = true;
            cx.notify();
        });
        let reopened_row0 = harness.find_by_name("Row 0").unwrap().bounds;
        assert!(
            reopened_row0.origin.y.0 >= dlg.origin.y.0
                && reopened_row0.origin.y.0 + reopened_row0.size.height.0
                    <= close_btn.origin.y.0 + 0.5,
            "reopened dialog should start scrolled to top with Row 0 visible ({reopened_row0:?})"
        );
    }
}
