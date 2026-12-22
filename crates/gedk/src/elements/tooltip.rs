//! Accessible `.tooltip(text)` element wrapper (`TooltipExt`, `TooltipElement`, `TooltipPlacement`).
//!
//! Shows after a configurable hover delay or immediately on keyboard focus, hides on Escape,
//! blur, or pointer leave, positions via [`anchored`] + [`deferred`] with automatic window-edge
//! flipping, and exposes the tooltip text as the wrapped element's accessible description.

use std::cell::RefCell;
use std::hash::{DefaultHasher, Hash, Hasher};
use std::rc::Rc;
use std::time::Duration;

use gedk_platform::AccessibilityRole;

use crate::a11y::AccessibilityNodeSpec;
use crate::app::App;
use crate::dispatch::DispatchNodeId;
use crate::element::{AnyElement, Element, ElementId, GlobalElementId, IntoElement};
use crate::elements::{AnchorCorner, TextElement, anchored, deferred, div};
use crate::entity::Subscription;
use crate::focus::FocusId;
use crate::geometry::{Bounds, Pixels, Point, point, px};
use crate::hitbox::HitboxBehavior;
use crate::layout::LayoutId;
use crate::style::{ParentElement, SharedString, Styled};
use crate::window::Window;

/// Default pointer-hover delay before a tooltip appears (450 ms).
pub const DEFAULT_TOOLTIP_DELAY: Duration = Duration::from_millis(450);

/// Preferred side of the target element where a tooltip opens before edge flipping.
#[derive(Debug, Copy, Clone, PartialEq, Eq, Default)]
pub enum TooltipPlacement {
    #[default]
    Bottom,
    Top,
}

#[derive(Default)]
pub(crate) struct TooltipWindowState {
    hovered_key: Option<u64>,
    hover_shown: bool,
    hover_token: u64,
    hover_timer: Option<Subscription>,
    focused_key: Option<u64>,
    focused_focus_id: Option<FocusId>,
    dismissed_key: Option<u64>,
    /// `(tip_key, dispatch_node)` for each non-inert, non-empty tooltip prepainted this frame.
    frame_live: Vec<(u64, DispatchNodeId)>,
}

impl TooltipWindowState {
    pub(crate) fn begin_frame(&mut self) {
        self.frame_live.clear();
    }

    fn record_live(&mut self, key: u64, node: DispatchNodeId) {
        self.frame_live.push((key, node));
    }

    /// Clears focused tooltip state immediately when keyboard focus leaves the descendant that
    /// activated it (e.g., blur, Tab to a plain control, or vanished-focus reconciliation).
    pub(crate) fn on_focus_change(&mut self, new_focus: Option<FocusId>) {
        if let Some(fk) = self.focused_key
            && self.focused_focus_id != new_focus
        {
            self.focused_key = None;
            self.focused_focus_id = None;
            if self.dismissed_key == Some(fk) && self.hovered_key != Some(fk) {
                self.dismissed_key = None;
            }
        }
    }

    /// Drops focused, hovered, and dismissed tooltip keys whose owners were not prepainted in the
    /// active frame (or were made inert outside the topmost modal overlay), or whose recorded
    /// focused descendant no longer holds `current_focus`.
    ///
    /// Returns `true` when the active visible tooltip key changed and a redraw is needed.
    pub(crate) fn reconcile_frame(
        &mut self,
        active_modal_dispatch: Option<&std::ops::Range<usize>>,
        current_focus: Option<FocusId>,
    ) -> bool {
        let prev_visible = self.visible_key();
        let is_live = |key: u64| {
            self.frame_live.iter().any(|&(k, node)| {
                k == key && active_modal_dispatch.is_none_or(|range| range.contains(&node.0))
            })
        };
        if let Some(fk) = self.focused_key
            && (!is_live(fk) || self.focused_focus_id != current_focus)
        {
            self.focused_key = None;
            self.focused_focus_id = None;
        }
        if let Some(hk) = self.hovered_key
            && !is_live(hk)
        {
            self.hovered_key = None;
            self.hover_shown = false;
            self.hover_timer = None;
            self.hover_token = self.hover_token.wrapping_add(1);
        }
        if let Some(dk) = self.dismissed_key
            && (!is_live(dk) || (self.focused_key != Some(dk) && self.hovered_key != Some(dk)))
        {
            self.dismissed_key = None;
        }
        self.visible_key() != prev_visible
    }

    pub(crate) fn dismiss_visible(&mut self) -> bool {
        let active = self.visible_key();
        if let Some(k) = active {
            self.dismissed_key = Some(k);
            self.hover_shown = false;
            self.hover_timer = None;
            true
        } else {
            false
        }
    }

    fn visible_key(&self) -> Option<u64> {
        if let Some(fk) = self.focused_key
            && self.dismissed_key != Some(fk)
        {
            return Some(fk);
        }
        if self.hover_shown
            && let Some(hk) = self.hovered_key
            && self.dismissed_key != Some(hk)
        {
            return Some(hk);
        }
        None
    }

    fn is_visible(&self, key: u64) -> bool {
        self.visible_key() == Some(key)
    }

    fn on_hover_change(&mut self, key: u64, hovered: bool) -> Option<u64> {
        if hovered {
            self.hovered_key = Some(key);
            self.hover_shown = false;
            self.hover_timer = None;
            self.hover_token = self.hover_token.wrapping_add(1);
            if self.dismissed_key == Some(key) {
                self.dismissed_key = None;
            }
            Some(self.hover_token)
        } else {
            if self.hovered_key == Some(key) {
                self.hovered_key = None;
                self.hover_shown = false;
                self.hover_timer = None;
                self.hover_token = self.hover_token.wrapping_add(1);
            }
            if self.dismissed_key == Some(key) && self.focused_key != Some(key) {
                self.dismissed_key = None;
            }
            None
        }
    }

    fn sync_focus(&mut self, key: u64, focused_id: Option<FocusId>) {
        if let Some(fid) = focused_id {
            if self.focused_key != Some(key) {
                self.focused_key = Some(key);
                if self.dismissed_key == Some(key) {
                    self.dismissed_key = None;
                }
            }
            self.focused_focus_id = Some(fid);
        } else if self.focused_key == Some(key) {
            self.focused_key = None;
            self.focused_focus_id = None;
            if self.dismissed_key == Some(key) && self.hovered_key != Some(key) {
                self.dismissed_key = None;
            }
        }
    }
}

/// Extension trait adding `.tooltip(text)` to any [`IntoElement`].
pub trait TooltipExt: IntoElement + Sized {
    /// Attaches an accessible tooltip to this element.
    ///
    /// The tooltip appears after a hover delay or immediately on keyboard focus, hides on Escape,
    /// blur, or pointer leave, flips at window edges, and is exposed as the element's accessible
    /// description.
    fn tooltip(self, text: impl Into<SharedString>) -> TooltipElement<Self::Element> {
        TooltipElement {
            child: self.into_element(),
            text: text.into(),
            delay: DEFAULT_TOOLTIP_DELAY,
            placement: TooltipPlacement::default(),
        }
    }
}

impl<E: IntoElement> TooltipExt for E {}

/// Element wrapper attaching an accessible, edge-flipping tooltip to any child [`Element`].
pub struct TooltipElement<E: Element> {
    child: E,
    text: SharedString,
    delay: Duration,
    placement: TooltipPlacement,
}

impl<E: Element> TooltipElement<E> {
    /// Overrides the hover delay before the tooltip opens (default 450 ms).
    pub fn tooltip_delay(mut self, delay: Duration) -> Self {
        self.delay = delay;
        self
    }

    /// Sets the preferred vertical side (`Top` or `Bottom`) before window-edge flipping.
    pub fn tooltip_placement(mut self, placement: TooltipPlacement) -> Self {
        self.placement = placement;
        self
    }
}

pub struct TooltipPrepaintState<P> {
    child_prepaint: P,
    overlay: Option<AnyElement>,
}

impl<E: Element> Element for TooltipElement<E> {
    type RequestLayoutState = E::RequestLayoutState;
    type PrepaintState = TooltipPrepaintState<E::PrepaintState>;

    fn id(&self) -> Option<ElementId> {
        self.child.id()
    }

    fn request_layout(
        &mut self,
        id: Option<&GlobalElementId>,
        window: &mut Window,
        cx: &mut App,
    ) -> (LayoutId, Self::RequestLayoutState) {
        self.child.request_layout(id, window, cx)
    }

    fn prepaint(
        &mut self,
        id: Option<&GlobalElementId>,
        bounds: Bounds<Pixels>,
        request_layout: &mut Self::RequestLayoutState,
        window: &mut Window,
        cx: &mut App,
    ) -> Self::PrepaintState {
        if window.is_inert() || self.text.is_empty() {
            let child_prepaint = self.child.prepaint(id, bounds, request_layout, window, cx);
            return TooltipPrepaintState {
                child_prepaint,
                overlay: None,
            };
        }

        let parent_dispatch = window.current_dispatch_node();
        let dispatch_node = window.push_dispatch_node();
        let key = id
            .map(GlobalElementId::stable_hash)
            .unwrap_or_else(|| window.next_anonymous_element_key(parent_dispatch));
        // Mix a domain tag so anonymous/keyed tooltip state never collides with sibling keys.
        let tip_key = {
            let mut h = DefaultHasher::new();
            "tooltip".hash(&mut h);
            key.hash(&mut h);
            h.finish()
        };

        let hitbox = window.insert_hitbox(
            bounds,
            HitboxBehavior::Normal,
            None,
            Some(dispatch_node),
            Some(tip_key),
        );
        {
            let state_rc: Rc<RefCell<TooltipWindowState>> = window.tooltip_state();
            let node = window.dispatch_node_mut(dispatch_node);
            node.element_key = Some(tip_key);
            node.bounds = bounds;
            node.hitbox_id = Some(hitbox);

            let delay = self.delay;
            node.hover.push(Rc::new(move |hovered, win, app| {
                let maybe_token = state_rc.borrow_mut().on_hover_change(tip_key, hovered);
                if let Some(tok) = maybe_token {
                    if delay.is_zero() {
                        let mut st = state_rc.borrow_mut();
                        if st.hovered_key == Some(tip_key) && st.hover_token == tok {
                            st.hover_shown = true;
                        }
                        win.mark_dirty();
                    } else {
                        let state_timer = Rc::clone(&state_rc);
                        let sub = app.after(delay, move |app| {
                            let mut st = state_timer.borrow_mut();
                            if st.hovered_key == Some(tip_key)
                                && st.hover_token == tok
                                && st.dismissed_key != Some(tip_key)
                            {
                                st.hover_shown = true;
                                st.hover_timer = None;
                                app.mark_needs_redraw();
                            }
                        });
                        state_rc.borrow_mut().hover_timer = Some(sub);
                    }
                } else {
                    win.mark_dirty();
                }
            }));
        }

        let a11y_start = window.accessibility_specs().len();
        let outer_a11y_parent = window.current_accessibility_parent();
        let focus_start = window.focus_hierarchy().registered_count();

        let child_prepaint = self.child.prepaint(id, bounds, request_layout, window, cx);

        window.pop_dispatch_node();

        // Check whether any focusable element inside the wrapped child currently holds keyboard focus.
        let focused_descendant = window.focused_id().filter(|fid| {
            window
                .focus_hierarchy()
                .registered_since(focus_start)
                .contains(fid)
        });
        let tip_state_rc = window.tooltip_state();
        let show_overlay = {
            let mut st = tip_state_rc.borrow_mut();
            st.record_live(tip_key, dispatch_node);
            st.sync_focus(tip_key, focused_descendant);
            st.is_visible(tip_key)
        };

        // Always expose the tooltip text as the wrapped element's accessible description + tooltip.
        let tip_text = self.text.as_str().to_string();
        let tip_a11y_key = {
            let mut h = DefaultHasher::new();
            "tooltip-node".hash(&mut h);
            tip_key.hash(&mut h);
            h.finish()
        };
        let specs = window.accessibility_specs_mut();
        let target_idx = specs[a11y_start..]
            .iter()
            .position(|s| s.parent_key == outer_a11y_parent)
            .map(|rel| a11y_start + rel)
            .or_else(|| (specs.len() > a11y_start).then_some(a11y_start));

        if let Some(idx) = target_idx {
            let spec = &mut specs[idx];
            if spec.description.is_none() {
                spec.description = Some(tip_text.clone());
            }
            spec.tooltip = Some(tip_text.clone());
            if show_overlay && !spec.described_by.contains(&tip_a11y_key) {
                spec.described_by.push(tip_a11y_key);
            }
        } else {
            let a11y_key =
                window.next_accessibility_key(Some(tip_key), None, AccessibilityRole::Container);
            let mut described_by = Vec::new();
            if show_overlay {
                described_by.push(tip_a11y_key);
            }
            window.push_accessibility_node(AccessibilityNodeSpec {
                key: a11y_key,
                parent_key: outer_a11y_parent,
                role: AccessibilityRole::Container,
                name: None,
                description: Some(tip_text.clone()),
                value: None,
                tooltip: Some(tip_text.clone()),
                bounds,
                focus_id: None,
                disabled: false,
                hidden: false,
                modal: false,
                busy: false,
                live: false,
                read_only: false,
                checked: None,
                selected: None,
                expanded: None,
                numeric_value: None,
                labelled_by: Vec::new(),
                described_by,
                active_descendant: None,
                text: None,
                on_click: None,
                on_set_value: None,
                on_set_numeric_value: None,
                on_increment: None,
                on_decrement: None,
            });
        }

        let overlay = if show_overlay {
            let theme = window.theme(cx);
            let bubble = div()
                .id(("tooltip-bubble", tip_key))
                .px(px(8.0))
                .py(px(5.0))
                .max_w(px(320.0))
                .rounded(theme.radius_sm)
                .bg(theme.surface_elevated)
                .border_1()
                .border_color(theme.border_strong)
                .shadow_md()
                .text_size(px(12.0))
                .text_color(theme.text)
                .a11y_role(AccessibilityRole::Tooltip)
                .a11y_key(tip_a11y_key)
                .a11y_name(tip_text.clone())
                .child(TextElement::new(tip_text).decorative());

            // Measure the tooltip bubble first so we can flip accurately at window edges.
            let mut measured_bubble = bubble.into_any_element();
            let vp = window.viewport_size();
            let lid = measured_bubble.request_layout(window, cx);
            window.compute_sublayout(lid, vp);
            let bubble_bounds = window.layout_bounds(lid, Point::ZERO);
            let tip_w = bubble_bounds.size.width.0.max(24.0);
            let tip_h = bubble_bounds.size.height.0.max(20.0);

            let gap = 6.0f32;
            let margin = 8.0f32;
            let target_top = bounds.origin.y.0;
            let target_bottom = bounds.origin.y.0 + bounds.size.height.0;
            let space_above = target_top - gap - margin;
            let space_below = vp.height.0 - target_bottom - gap - margin;

            let place_top = match self.placement {
                TooltipPlacement::Bottom => {
                    if space_below >= tip_h {
                        false
                    } else {
                        space_above >= tip_h || space_above > space_below
                    }
                }
                TooltipPlacement::Top => {
                    if space_above >= tip_h {
                        true
                    } else {
                        !(space_below >= tip_h || space_below > space_above)
                    }
                }
            };

            let x = (bounds.origin.x.0 + (bounds.size.width.0 - tip_w) * 0.5)
                .clamp(margin, (vp.width.0 - tip_w - margin).max(margin));
            let (anchor_corner, anchor_pos) = if place_top {
                (AnchorCorner::BottomLeft, point(px(x), px(target_top - gap)))
            } else {
                (AnchorCorner::TopLeft, point(px(x), px(target_bottom + gap)))
            };

            let mut overlay_el = deferred(
                anchored()
                    .position(anchor_pos)
                    .anchor(anchor_corner)
                    .snap_to_window_with_margin(px(margin))
                    .child(measured_bubble),
            )
            .with_priority(100)
            .into_any_element();

            let olid = overlay_el.request_layout(window, cx);
            window.compute_sublayout(olid, vp);
            overlay_el.prepaint_with_origin(Point::ZERO, window, cx);
            Some(overlay_el)
        } else {
            None
        };

        TooltipPrepaintState {
            child_prepaint,
            overlay,
        }
    }

    fn paint(
        &mut self,
        id: Option<&GlobalElementId>,
        bounds: Bounds<Pixels>,
        request_layout: &mut Self::RequestLayoutState,
        prepaint: &mut Self::PrepaintState,
        window: &mut Window,
        cx: &mut App,
    ) {
        self.child.paint(
            id,
            bounds,
            request_layout,
            &mut prepaint.child_prepaint,
            window,
            cx,
        );
        if let Some(overlay) = &mut prepaint.overlay {
            overlay.paint(window, cx);
        }
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use gedk_platform::{AccessibilityRole, Modifiers};

    use super::*;
    use crate::app::Context;
    use crate::element::Render;
    use crate::elements::{button, div};
    use crate::focus::FocusHandle;
    use crate::testing::TestApp;

    struct TooltipView {
        btn1: FocusHandle,
        btn2: FocusHandle,
        bottom_btn: FocusHandle,
    }

    impl Render for TooltipView {
        fn render(&mut self, _win: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
            div()
                .size_full()
                .flex()
                .flex_col()
                .justify_between()
                .p(px(12.0))
                .child(
                    div()
                        .flex()
                        .flex_row()
                        .gap(px(12.0))
                        .child(
                            button("save", "Save")
                                .track_focus(&self.btn1)
                                .tooltip("Save current document (Ctrl+S)"),
                        )
                        .child(button("other", "Other").track_focus(&self.btn2)),
                )
                .child(
                    button("bottom-action", "Bottom Action")
                        .track_focus(&self.bottom_btn)
                        .tooltip("Flips above when near bottom edge"),
                )
        }
    }

    #[test]
    fn tooltip_hover_delay_focus_escape_blur_description_and_edge_flip() {
        let mut harness = TestApp::open_window(420.0, 220.0, |app| {
            app.new_entity(|cx| TooltipView {
                btn1: cx.focus_handle().tab_index(0),
                btn2: cx.focus_handle().tab_index(1),
                bottom_btn: cx.focus_handle().tab_index(2),
            })
        });

        // Accessible description is always present on the wrapped button even before hover/focus.
        let save_btn = harness.find_by_name("Save").expect("save button");
        assert_eq!(
            save_btn.description.as_deref(),
            Some("Save current document (Ctrl+S)")
        );
        assert_eq!(
            save_btn.tooltip.as_deref(),
            Some("Save current document (Ctrl+S)")
        );
        assert!(
            harness.find_by_role(AccessibilityRole::Tooltip).is_empty(),
            "tooltip overlay should not be visible initially"
        );

        // Hover over Save button: not visible before delay, visible after delay.
        let (sx, sy) = save_btn.center();
        harness.move_mouse(sx, sy);
        harness.advance_timers(Duration::from_millis(200));
        assert!(
            harness.find_by_role(AccessibilityRole::Tooltip).is_empty(),
            "tooltip should wait for hover delay"
        );

        harness.advance_timers(Duration::from_millis(300));
        let tips = harness.find_by_role(AccessibilityRole::Tooltip);
        assert_eq!(tips.len(), 1, "tooltip should appear after hover delay");
        assert_eq!(
            tips[0].name.as_deref(),
            Some("Save current document (Ctrl+S)")
        );
        // Save button should link described_by to the visible tooltip node.
        let save_after = harness.find_by_name("Save").unwrap();
        assert!(save_after.described_by.contains(&tips[0].key));

        // Escape hides the tooltip cleanly without moving focus.
        harness.press_key("escape", Modifiers::empty());
        assert!(
            harness.find_by_role(AccessibilityRole::Tooltip).is_empty(),
            "Escape should dismiss visible tooltip"
        );

        // Pointer leave clears hover state.
        harness.pointer_exit();

        // Keyboard focus shows tooltip immediately (no hover delay).
        harness.press_key("tab", Modifiers::empty());
        let tips = harness.find_by_role(AccessibilityRole::Tooltip);
        assert_eq!(
            tips.len(),
            1,
            "keyboard focus should show tooltip immediately"
        );

        // Tab to next button (blur) hides tooltip.
        harness.press_key("tab", Modifiers::empty());
        assert!(
            harness.find_by_role(AccessibilityRole::Tooltip).is_empty(),
            "blurring element should hide tooltip"
        );

        // Tab to bottom button near window bottom edge: tooltip should flip ABOVE the button.
        harness.press_key("tab", Modifiers::empty());
        let bottom_btn = harness.find_by_name("Bottom Action").unwrap();
        let tips = harness.find_by_role(AccessibilityRole::Tooltip);
        assert_eq!(tips.len(), 1);
        assert!(
            tips[0].bounds.origin.y.0 + tips[0].bounds.size.height.0
                <= bottom_btn.bounds.origin.y.0,
            "tooltip near bottom edge ({:?}) should flip above button ({:?})",
            tips[0].bounds,
            bottom_btn.bounds
        );
    }

    struct DynamicTooltipView {
        show_a: bool,
        a_text: &'static str,
        a_inert: bool,
    }

    impl Render for DynamicTooltipView {
        fn render(&mut self, _win: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
            let mut root = div().size_full().flex().flex_col().gap(px(20.0));
            if self.show_a {
                let mut wrap = div().id("a-wrap").child(button("a", "A"));
                if self.a_inert {
                    wrap = wrap.inert(true);
                }
                root = root.child(wrap.tooltip(self.a_text));
            }
            root.child(button("bare", "Bare")).child(
                div()
                    .id("b-wrap")
                    .child(button("b", "B"))
                    .tooltip("tip B")
                    .tooltip_delay(Duration::ZERO),
            )
        }
    }

    #[test]
    fn removing_or_hiding_focused_tooltip_does_not_suppress_hover_tooltips() {
        let mut harness = TestApp::open_window(500.0, 400.0, |app| {
            app.new_entity(|_| DynamicTooltipView {
                show_a: true,
                a_text: "tip A",
                a_inert: false,
            })
        });

        // Focus button A inside keyed tooltip A -> tip A appears.
        harness.press_key("tab", Modifiers::empty());
        let tips: Vec<_> = harness
            .find_by_role(AccessibilityRole::Tooltip)
            .into_iter()
            .filter_map(|n| n.name)
            .collect();
        assert_eq!(tips, vec!["tip A"]);

        // Remove tooltip A -> focus restores to plain "Bare", no tooltip remains.
        harness.update_root(|this, cx| {
            this.show_a = false;
            cx.notify();
        });
        assert_eq!(
            harness.focused_node().and_then(|n| n.name).as_deref(),
            Some("Bare")
        );
        assert!(harness.find_by_role(AccessibilityRole::Tooltip).is_empty());

        // Hovering unrelated keyed tooltip B (zero delay) must show "tip B".
        let (bx, by) = harness.find_by_name("B").unwrap().center();
        harness.move_mouse(bx, by);
        let tips: Vec<_> = harness
            .find_by_role(AccessibilityRole::Tooltip)
            .into_iter()
            .filter_map(|n| n.name)
            .collect();
        assert_eq!(
            tips,
            vec!["tip B"],
            "hovering tooltip B after removing focused tooltip A must show tip B"
        );

        // Re-mount A, focus A, then clear A's tooltip text -> must not block B either.
        harness.pointer_exit();
        harness.update_root(|this, cx| {
            this.show_a = true;
            this.a_text = "tip A";
            cx.notify();
        });
        // Tab until A is focused again.
        for _ in 0..3 {
            if harness.focused_node().and_then(|n| n.name).as_deref() == Some("A") {
                break;
            }
            harness.press_key("tab", Modifiers::empty());
        }
        assert_eq!(
            harness.focused_node().and_then(|n| n.name).as_deref(),
            Some("A")
        );
        assert_eq!(harness.find_by_role(AccessibilityRole::Tooltip).len(), 1);

        harness.update_root(|this, cx| {
            this.a_text = "";
            cx.notify();
        });
        assert!(harness.find_by_role(AccessibilityRole::Tooltip).is_empty());
        let (bx, by) = harness.find_by_name("B").unwrap().center();
        harness.move_mouse(bx, by);
        let tips: Vec<_> = harness
            .find_by_role(AccessibilityRole::Tooltip)
            .into_iter()
            .filter_map(|n| n.name)
            .collect();
        assert_eq!(
            tips,
            vec!["tip B"],
            "emptying a focused tooltip's text must drop stale focused_key"
        );

        // Removing a hovered tooltip while its delay timer is pending cancels the timer cleanly.
        harness.pointer_exit();
        harness.update_root(|this, cx| {
            this.a_text = "tip A";
            cx.notify();
        });
        // Move focus away from A onto Bare, then hover A (default 450ms delay) and remove A.
        harness.click_by_name("Bare");
        let (ax, ay) = harness.find_by_name("A").unwrap().center();
        harness.move_mouse(ax, ay);
        harness.update_root(|this, cx| {
            this.show_a = false;
            cx.notify();
        });
        harness.advance_timers(Duration::from_millis(600));
        assert!(
            harness.find_by_role(AccessibilityRole::Tooltip).is_empty(),
            "removed hovered tooltip must not trigger after its timer elapses"
        );
    }

    #[test]
    fn blurring_tooltip_descendant_clears_focused_state_before_next_frame() {
        let mut harness = TestApp::open_window(500.0, 400.0, |app| {
            app.new_entity(|_| DynamicTooltipView {
                show_a: true,
                a_text: "tip A",
                a_inert: false,
            })
        });

        // Focus button A inside tooltip A -> tip A is shown.
        harness.press_key("tab", Modifiers::empty());
        assert_eq!(harness.find_by_role(AccessibilityRole::Tooltip).len(), 1);

        // Blur the window directly without an intervening draw: focused_key must clear
        // immediately so Escape does not see a phantom visible tooltip and hovering B works.
        {
            let mut app = std::mem::take(harness.app_mut());
            harness.window_mut().blur(&mut app);
            *harness.app_mut() = app;
        }
        assert!(
            !harness
                .window()
                .tooltip_state()
                .borrow_mut()
                .dismiss_visible(),
            "blurring descendant must immediately clear focused tooltip state"
        );
        let (bx, by) = harness.find_by_name("B").unwrap().center();
        harness.move_mouse(bx, by);
        let tips: Vec<_> = harness
            .find_by_role(AccessibilityRole::Tooltip)
            .into_iter()
            .filter_map(|n| n.name)
            .collect();
        assert_eq!(tips, vec!["tip B"]);
    }
}
