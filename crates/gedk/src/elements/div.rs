//! `div()` container element with full `Styled`, interactive state styles
//! (`.hover()`, `.active()`, `.focus()`), focus tracking, capture/bubble event handlers,
//! drag & drop, scroll overflow, clipping, and AccessKit semantic integration.

use std::any::TypeId;
use std::rc::Rc;

use gedk_platform::{AccessibilityRole, Rect};

use crate::a11y::{
    A11yClickHandler, A11yNumericValueHandler, A11yStepHandler, A11yValueHandler,
    AccessibilityNodeSpec,
};
use crate::action::Action;
use crate::app::App;
use crate::dispatch::{
    ActionListenerEntry, ClickEvent, ClickListener, DispatchNodeId, DispatchPhase,
    DragStartListener, DropFilesEvent, DropFilesListener, DropListenerEntry, FocusChangeListener,
    HoverListener, ImePreeditEvent, ImePreeditListener, KeyDownEvent, KeyDownListener, KeyUpEvent,
    KeyUpListener, MagnifyGestureEvent, MagnifyListener, MouseButton, MouseDownEvent,
    MouseDownListener, MouseMoveEvent, MouseMoveListener, MouseUpEvent, MouseUpListener,
    ScrollListener, ScrollWheelEvent, TextInputEvent, TextInputListener, TouchEvent, TouchListener,
};
use crate::element::{AnyElement, Element, ElementId, GlobalElementId, IntoElement};
use crate::focus::FocusHandle;
use crate::geometry::{Bounds, Pixels, Point, px};
use crate::hitbox::{HitboxBehavior, HitboxId};
use crate::keymap::KeyContext;
use crate::layout::LayoutId;
use crate::style::{
    FontFeatures, FontWeight, Overflow, ParentElement, Style, StyleRefinement, Styled,
};
use crate::window::{TextStyle, Window};

/// Constructs a new [`Div`] element builder.
pub fn div() -> Div {
    Div::new()
}

struct A11yBuilder {
    role: AccessibilityRole,
    explicit_key: Option<u64>,
    name: Option<String>,
    description: Option<String>,
    value: Option<String>,
    tooltip: Option<String>,
    disabled: bool,
    hidden: bool,
    modal: bool,
    busy: bool,
    live: bool,
    read_only: bool,
    checked: Option<bool>,
    selected: Option<bool>,
    expanded: Option<bool>,
    numeric: Option<(f64, f64, f64, f64)>,
    labelled_by: Vec<u64>,
    described_by: Vec<u64>,
    active_descendant: Option<u64>,
    on_click: Option<A11yClickHandler>,
    on_set_value: Option<A11yValueHandler>,
    on_set_numeric_value: Option<A11yNumericValueHandler>,
    on_increment: Option<A11yStepHandler>,
    on_decrement: Option<A11yStepHandler>,
}

#[derive(Default)]
struct DivInteractive {
    hover_style: Option<Box<StyleRefinement>>,
    active_style: Option<Box<StyleRefinement>>,
    focus_style: Option<Box<StyleRefinement>>,
    hitbox_behavior: HitboxBehavior,
    focus_handle: Option<FocusHandle>,
    pointer_focus_id: Option<crate::focus::FocusId>,
    key_context: Option<KeyContext>,
    mouse_down: Vec<MouseDownListener>,
    mouse_up: Vec<MouseUpListener>,
    mouse_move: Vec<MouseMoveListener>,
    click: Vec<ClickListener>,
    hover: Vec<HoverListener>,
    scroll: Vec<ScrollListener>,
    key_down: Vec<KeyDownListener>,
    key_up: Vec<KeyUpListener>,
    drag_start: Option<DragStartListener>,
    drop: Vec<DropListenerEntry>,
    drop_files: Vec<DropFilesListener>,
    touch: Vec<TouchListener>,
    magnify: Vec<MagnifyListener>,
    text_input: Vec<TextInputListener>,
    ime_preedit: Vec<ImePreeditListener>,
    focus_change: Vec<FocusChangeListener>,
    actions: Vec<ActionListenerEntry>,
    a11y: Option<A11yBuilder>,
    scroll_handle: Option<crate::scroll::ScrollHandle>,
    hide_scrollbars: bool,
}

/// Core layout, styling, interaction, and accessibility container element.
pub struct Div {
    id: Option<ElementId>,
    style: StyleRefinement,
    children: Vec<AnyElement>,
    interactive: Option<Box<DivInteractive>>,
    inert: bool,
}

impl Default for Div {
    fn default() -> Self {
        Self::new()
    }
}

impl Div {
    pub fn new() -> Self {
        Self {
            id: None,
            style: StyleRefinement::default(),
            children: Vec::new(),
            interactive: None,
            inert: false,
        }
    }

    #[inline]
    fn interactive_mut(&mut self) -> &mut DivInteractive {
        self.interactive
            .get_or_insert_with(|| Box::new(DivInteractive::default()))
    }

    /// Assigns a stable explicit [`ElementId`] for cross-frame state, scroll, accessibility, and
    /// pointer gesture ownership. Anonymous elements use positional identity within their keyed
    /// ancestor (`(ancestor_id_stack, parent_key, sibling_ordinal)`), so reorderable or
    /// conditionally replaced interactive siblings under the same parent must set distinct `.id()`s.
    pub fn id(mut self, id: impl Into<ElementId>) -> Self {
        self.id = Some(id.into());
        self
    }

    /// Attaches a programmatic [`crate::ScrollHandle`] to this scrollable `Div` so callers can
    /// read or update its scroll offset (`scroll_to_top`, `scroll_to_bottom`, `scroll_into_view`).
    pub fn track_scroll(mut self, handle: &crate::scroll::ScrollHandle) -> Self {
        self.interactive_mut().scroll_handle = Some(handle.clone());
        self
    }

    /// Hides the automatic visual scrollbar overlay on this scrollable `Div`.
    pub fn hide_scrollbars(mut self) -> Self {
        self.interactive_mut().hide_scrollbars = true;
        self
    }

    // ---- Conditional & child builders ----

    pub fn child(mut self, child: impl IntoElement) -> Self {
        self.children.push(child.into_any_element());
        self
    }

    pub fn children(mut self, children: impl IntoIterator<Item = impl IntoElement>) -> Self {
        self.children
            .extend(children.into_iter().map(IntoElement::into_any_element));
        self
    }

    pub fn when(self, condition: bool, then: impl FnOnce(Self) -> Self) -> Self {
        if condition { then(self) } else { self }
    }

    pub fn when_some<T>(self, option: Option<T>, then: impl FnOnce(Self, T) -> Self) -> Self {
        if let Some(val) = option {
            then(self, val)
        } else {
            self
        }
    }

    // ---- Interactive state styles ----

    pub fn hover(mut self, f: impl FnOnce(StyleRefinement) -> StyleRefinement) -> Self {
        let inter = self.interactive_mut();
        let base = inter.hover_style.take().map(|b| *b).unwrap_or_default();
        inter.hover_style = Some(Box::new(f(base)));
        self
    }

    pub fn active(mut self, f: impl FnOnce(StyleRefinement) -> StyleRefinement) -> Self {
        let inter = self.interactive_mut();
        let base = inter.active_style.take().map(|b| *b).unwrap_or_default();
        inter.active_style = Some(Box::new(f(base)));
        self
    }

    pub fn focus(mut self, f: impl FnOnce(StyleRefinement) -> StyleRefinement) -> Self {
        let inter = self.interactive_mut();
        let base = inter.focus_style.take().map(|b| *b).unwrap_or_default();
        inter.focus_style = Some(Box::new(f(base)));
        self
    }

    // ---- Hitbox, focus, and key context ----

    pub fn occlude(mut self) -> Self {
        self.interactive_mut().hitbox_behavior = HitboxBehavior::BlockMouse;
        self
    }

    pub fn block_mouse_except_scroll(mut self) -> Self {
        self.interactive_mut().hitbox_behavior = HitboxBehavior::BlockMouseExceptScroll;
        self
    }

    pub fn track_focus(mut self, handle: &FocusHandle) -> Self {
        self.interactive_mut().focus_handle = Some(handle.clone());
        self
    }

    /// Direct pointer presses to an existing focus target without registering a second Tab stop.
    pub(crate) fn pointer_focus(mut self, handle: &FocusHandle) -> Self {
        self.interactive_mut().pointer_focus_id = Some(handle.id);
        self
    }

    pub fn key_context(mut self, context: impl Into<String>) -> Self {
        self.interactive_mut().key_context = Some(KeyContext::parse(&context.into()));
        self
    }

    // ---- Event handlers (Bubble & Capture) ----

    pub fn on_click(
        mut self,
        handler: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
    ) -> Self {
        self.interactive_mut()
            .click
            .push(Rc::new(move |ev, phase, win, app| {
                if phase == DispatchPhase::Bubble {
                    handler(ev, win, app);
                }
            }));
        self
    }

    pub fn capture_click(
        mut self,
        handler: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
    ) -> Self {
        self.interactive_mut()
            .click
            .push(Rc::new(move |ev, phase, win, app| {
                if phase == DispatchPhase::Capture {
                    handler(ev, win, app);
                }
            }));
        self
    }

    pub fn on_mouse_down(
        mut self,
        button: MouseButton,
        handler: impl Fn(&MouseDownEvent, &mut Window, &mut App) + 'static,
    ) -> Self {
        self.interactive_mut()
            .mouse_down
            .push(Rc::new(move |ev, phase, win, app| {
                if phase == DispatchPhase::Bubble && ev.button == button {
                    handler(ev, win, app);
                }
            }));
        self
    }

    pub fn capture_mouse_down(
        mut self,
        button: MouseButton,
        handler: impl Fn(&MouseDownEvent, &mut Window, &mut App) + 'static,
    ) -> Self {
        self.interactive_mut()
            .mouse_down
            .push(Rc::new(move |ev, phase, win, app| {
                if phase == DispatchPhase::Capture && ev.button == button {
                    handler(ev, win, app);
                }
            }));
        self
    }

    pub fn on_mouse_up(
        mut self,
        button: MouseButton,
        handler: impl Fn(&MouseUpEvent, &mut Window, &mut App) + 'static,
    ) -> Self {
        self.interactive_mut()
            .mouse_up
            .push(Rc::new(move |ev, phase, win, app| {
                if phase == DispatchPhase::Bubble && ev.button == button {
                    handler(ev, win, app);
                }
            }));
        self
    }

    pub fn on_mouse_move(
        mut self,
        handler: impl Fn(&MouseMoveEvent, &mut Window, &mut App) + 'static,
    ) -> Self {
        self.interactive_mut()
            .mouse_move
            .push(Rc::new(move |ev, phase, win, app| {
                if phase == DispatchPhase::Bubble {
                    handler(ev, win, app);
                }
            }));
        self
    }

    pub fn on_hover(mut self, handler: impl Fn(bool, &mut Window, &mut App) + 'static) -> Self {
        self.interactive_mut().hover.push(Rc::new(handler));
        self
    }

    pub fn on_scroll_wheel(
        mut self,
        handler: impl Fn(&ScrollWheelEvent, &mut Window, &mut App) + 'static,
    ) -> Self {
        self.interactive_mut()
            .scroll
            .push(Rc::new(move |ev, phase, win, app| {
                if phase == DispatchPhase::Bubble {
                    handler(ev, win, app);
                }
            }));
        self
    }

    pub fn on_scroll(
        self,
        handler: impl Fn(&ScrollWheelEvent, &mut Window, &mut App) + 'static,
    ) -> Self {
        self.on_scroll_wheel(handler)
    }

    pub fn capture_scroll_wheel(
        mut self,
        handler: impl Fn(&ScrollWheelEvent, &mut Window, &mut App) + 'static,
    ) -> Self {
        self.interactive_mut()
            .scroll
            .push(Rc::new(move |ev, phase, win, app| {
                if phase == DispatchPhase::Capture {
                    handler(ev, win, app);
                }
            }));
        self
    }

    pub fn on_key_down(
        mut self,
        handler: impl Fn(&KeyDownEvent, &mut Window, &mut App) + 'static,
    ) -> Self {
        self.interactive_mut()
            .key_down
            .push(Rc::new(move |ev, phase, win, app| {
                if phase == DispatchPhase::Bubble {
                    handler(ev, win, app);
                }
            }));
        self
    }

    pub fn capture_key_down(
        mut self,
        handler: impl Fn(&KeyDownEvent, &mut Window, &mut App) + 'static,
    ) -> Self {
        self.interactive_mut()
            .key_down
            .push(Rc::new(move |ev, phase, win, app| {
                if phase == DispatchPhase::Capture {
                    handler(ev, win, app);
                }
            }));
        self
    }

    pub fn on_key_up(
        mut self,
        handler: impl Fn(&KeyUpEvent, &mut Window, &mut App) + 'static,
    ) -> Self {
        self.interactive_mut()
            .key_up
            .push(Rc::new(move |ev, phase, win, app| {
                if phase == DispatchPhase::Bubble {
                    handler(ev, win, app);
                }
            }));
        self
    }

    pub fn on_focus(mut self, handler: impl Fn(&mut Window, &mut App) + 'static) -> Self {
        self.interactive_mut()
            .focus_change
            .push(Rc::new(move |focused, win, app| {
                if focused {
                    handler(win, app);
                }
            }));
        self
    }

    pub fn on_blur(mut self, handler: impl Fn(&mut Window, &mut App) + 'static) -> Self {
        self.interactive_mut()
            .focus_change
            .push(Rc::new(move |focused, win, app| {
                if !focused {
                    handler(win, app);
                }
            }));
        self
    }

    pub fn on_action<A: Action>(
        mut self,
        handler: impl Fn(&A, &mut Window, &mut App) + 'static,
    ) -> Self {
        self.interactive_mut().actions.push(ActionListenerEntry {
            action_type: TypeId::of::<A>(),
            handler: Rc::new(move |act, phase, win, app| {
                if phase == DispatchPhase::Bubble
                    && let Some(typed) = act.as_any().downcast_ref::<A>()
                {
                    handler(typed, win, app);
                }
            }),
        });
        self
    }

    pub fn capture_action<A: Action>(
        mut self,
        handler: impl Fn(&A, &mut Window, &mut App) + 'static,
    ) -> Self {
        self.interactive_mut().actions.push(ActionListenerEntry {
            action_type: TypeId::of::<A>(),
            handler: Rc::new(move |act, phase, win, app| {
                if phase == DispatchPhase::Capture
                    && let Some(typed) = act.as_any().downcast_ref::<A>()
                {
                    handler(typed, win, app);
                }
            }),
        });
        self
    }

    pub fn on_drag<P: 'static>(
        mut self,
        payload: P,
        on_start: impl Fn(&P, Point<Pixels>, &mut Window, &mut App) + 'static,
    ) -> Self {
        let payload_rc: Rc<P> = Rc::new(payload);
        self.interactive_mut().drag_start = Some(Rc::new(move |pos, win, app| {
            on_start(&payload_rc, pos, win, app);
            (
                TypeId::of::<P>(),
                Rc::clone(&payload_rc) as Rc<dyn std::any::Any>,
            )
        }));
        self
    }

    pub fn on_drop<P: 'static>(
        mut self,
        handler: impl Fn(&P, &mut Window, &mut App) + 'static,
    ) -> Self {
        self.interactive_mut().drop.push(DropListenerEntry {
            payload_type: TypeId::of::<P>(),
            handler: Rc::new(move |any_payload, phase, win, app| {
                if phase == DispatchPhase::Bubble
                    && let Some(typed) = any_payload.downcast_ref::<P>()
                {
                    handler(typed, win, app);
                }
            }),
        });
        self
    }

    pub fn capture_drop<P: 'static>(
        mut self,
        handler: impl Fn(&P, &mut Window, &mut App) + 'static,
    ) -> Self {
        self.interactive_mut().drop.push(DropListenerEntry {
            payload_type: TypeId::of::<P>(),
            handler: Rc::new(move |any_payload, phase, win, app| {
                if phase == DispatchPhase::Capture
                    && let Some(typed) = any_payload.downcast_ref::<P>()
                {
                    handler(typed, win, app);
                }
            }),
        });
        self
    }

    pub fn on_drop_files(
        mut self,
        handler: impl Fn(&DropFilesEvent, &mut Window, &mut App) + 'static,
    ) -> Self {
        self.interactive_mut()
            .drop_files
            .push(Rc::new(move |ev, phase, win, app| {
                if phase == DispatchPhase::Bubble {
                    handler(ev, win, app);
                }
            }));
        self
    }

    pub fn capture_drop_files(
        mut self,
        handler: impl Fn(&DropFilesEvent, &mut Window, &mut App) + 'static,
    ) -> Self {
        self.interactive_mut()
            .drop_files
            .push(Rc::new(move |ev, phase, win, app| {
                if phase == DispatchPhase::Capture {
                    handler(ev, win, app);
                }
            }));
        self
    }

    pub fn on_touch(
        mut self,
        handler: impl Fn(&TouchEvent, &mut Window, &mut App) + 'static,
    ) -> Self {
        self.interactive_mut()
            .touch
            .push(Rc::new(move |ev, phase, win, app| {
                if phase == DispatchPhase::Bubble {
                    handler(ev, win, app);
                }
            }));
        self
    }

    pub fn on_magnify(
        mut self,
        handler: impl Fn(&MagnifyGestureEvent, &mut Window, &mut App) + 'static,
    ) -> Self {
        self.interactive_mut()
            .magnify
            .push(Rc::new(move |ev, phase, win, app| {
                if phase == DispatchPhase::Bubble {
                    handler(ev, win, app);
                }
            }));
        self
    }

    pub fn on_text_input(
        mut self,
        handler: impl Fn(&TextInputEvent, &mut Window, &mut App) + 'static,
    ) -> Self {
        self.interactive_mut()
            .text_input
            .push(Rc::new(move |ev, phase, win, app| {
                if phase == DispatchPhase::Bubble {
                    handler(ev, win, app);
                }
            }));
        self
    }

    pub fn on_ime_preedit(
        mut self,
        handler: impl Fn(&ImePreeditEvent, &mut Window, &mut App) + 'static,
    ) -> Self {
        self.interactive_mut()
            .ime_preedit
            .push(Rc::new(move |ev, phase, win, app| {
                if phase == DispatchPhase::Bubble {
                    handler(ev, win, app);
                }
            }));
        self
    }

    // ---- Accessibility builders ----

    fn ensure_a11y(&mut self) -> &mut A11yBuilder {
        self.interactive_mut()
            .a11y
            .get_or_insert_with(|| A11yBuilder {
                role: AccessibilityRole::Container,
                explicit_key: None,
                name: None,
                description: None,
                value: None,
                tooltip: None,
                disabled: false,
                hidden: false,
                modal: false,
                busy: false,
                live: false,
                read_only: false,
                checked: None,
                selected: None,
                expanded: None,
                numeric: None,
                labelled_by: Vec::new(),
                described_by: Vec::new(),
                active_descendant: None,
                on_click: None,
                on_set_value: None,
                on_set_numeric_value: None,
                on_increment: None,
                on_decrement: None,
            })
    }

    pub fn a11y_role(mut self, role: AccessibilityRole) -> Self {
        self.ensure_a11y().role = role;
        self
    }

    pub fn a11y_name(mut self, name: impl Into<String>) -> Self {
        self.ensure_a11y().name = Some(name.into());
        self
    }

    pub fn a11y_description(mut self, desc: impl Into<String>) -> Self {
        self.ensure_a11y().description = Some(desc.into());
        self
    }

    pub fn a11y_value(mut self, value: impl Into<String>) -> Self {
        self.ensure_a11y().value = Some(value.into());
        self
    }

    pub fn a11y_tooltip(mut self, tip: impl Into<String>) -> Self {
        self.ensure_a11y().tooltip = Some(tip.into());
        self
    }

    pub fn a11y_disabled(mut self, disabled: bool) -> Self {
        self.ensure_a11y().disabled = disabled;
        self
    }

    pub fn a11y_modal(mut self, modal: bool) -> Self {
        self.ensure_a11y().modal = modal;
        self
    }

    pub fn a11y_busy(mut self, busy: bool) -> Self {
        self.ensure_a11y().busy = busy;
        self
    }

    /// Makes this node a polite live region: assistive technology announces the text of the
    /// node and its descendants when it changes, without moving focus. Use it for status
    /// messages.
    pub fn a11y_live(mut self, live: bool) -> Self {
        self.ensure_a11y().live = live;
        self
    }

    pub fn a11y_read_only(mut self, read_only: bool) -> Self {
        self.ensure_a11y().read_only = read_only;
        self
    }

    pub fn a11y_checked(mut self, checked: bool) -> Self {
        self.ensure_a11y().checked = Some(checked);
        self
    }

    pub fn a11y_selected(mut self, selected: bool) -> Self {
        self.ensure_a11y().selected = Some(selected);
        self
    }

    pub fn a11y_expanded(mut self, expanded: bool) -> Self {
        self.ensure_a11y().expanded = Some(expanded);
        self
    }

    pub fn a11y_key(mut self, key: u64) -> Self {
        self.ensure_a11y().explicit_key = Some(key);
        self
    }

    pub fn a11y_labelled_by(mut self, target_key: u64) -> Self {
        self.ensure_a11y().labelled_by.push(target_key);
        self
    }

    pub fn a11y_described_by(mut self, target_key: u64) -> Self {
        self.ensure_a11y().described_by.push(target_key);
        self
    }

    /// Exposes the node keyed `target_key` (see [`Self::a11y_key`]) as this element's active
    /// descendant: the item a screen reader treats as focused while keyboard focus stays here.
    pub fn a11y_active_descendant(mut self, target_key: u64) -> Self {
        self.ensure_a11y().active_descendant = Some(target_key);
        self
    }

    pub fn a11y_numeric(mut self, value: f64, min: f64, max: f64, step: f64) -> Self {
        self.ensure_a11y().numeric = Some((value, min, max, step));
        self
    }

    /// Handles assistive technology's default action (Click) without taking pointer
    /// input. Without this, the action runs the element's `on_click` handlers.
    pub fn on_a11y_click(mut self, handler: impl Fn(&mut Window, &mut App) + 'static) -> Self {
        self.ensure_a11y().on_click = Some(Rc::new(handler));
        self
    }

    pub fn on_a11y_set_value(
        mut self,
        handler: impl Fn(&str, &mut Window, &mut App) + 'static,
    ) -> Self {
        self.ensure_a11y().on_set_value = Some(Rc::new(handler));
        self
    }

    pub fn on_a11y_set_numeric_value(
        mut self,
        handler: impl Fn(f64, &mut Window, &mut App) + 'static,
    ) -> Self {
        self.ensure_a11y().on_set_numeric_value = Some(Rc::new(handler));
        self
    }

    pub fn on_a11y_increment(mut self, handler: impl Fn(&mut Window, &mut App) + 'static) -> Self {
        self.ensure_a11y().on_increment = Some(Rc::new(handler));
        self
    }

    pub fn on_a11y_decrement(mut self, handler: impl Fn(&mut Window, &mut App) + 'static) -> Self {
        self.ensure_a11y().on_decrement = Some(Rc::new(handler));
        self
    }

    /// Marks this subtree inert to hit testing, focus registration, event dispatch, and AccessKit
    /// emission while still laying out and painting normally (e.g. behind a modal dialog).
    pub fn inert(mut self, inert: bool) -> Self {
        self.inert = inert;
        self
    }
}

impl Styled for Div {
    fn style(&mut self) -> &mut StyleRefinement {
        &mut self.style
    }
}

impl ParentElement for Div {
    fn child(self, child: impl IntoElement) -> Self {
        Div::child(self, child)
    }

    fn children(self, children: impl IntoIterator<Item = impl IntoElement>) -> Self {
        Div::children(self, children)
    }
}

pub struct DivLayoutState {
    layout_id: LayoutId,
    resolved_base_style: Style,
    pushed_text_style: Option<TextStyle>,
    pushed_font_features: Option<FontFeatures>,
    pushed_font_weight: Option<FontWeight>,
}

pub struct DivPrepaintState {
    element_key: Option<u64>,
    _hitbox_id: Option<HitboxId>,
    _dispatch_node: Option<DispatchNodeId>,
    clip_x: bool,
    clip_y: bool,
    scroll_x: bool,
    scroll_y: bool,
    content_size: crate::geometry::Size<Pixels>,
    scroll_offset: Point<Pixels>,
    show_scrollbars: bool,
    inert: bool,
}

impl Element for Div {
    type RequestLayoutState = DivLayoutState;
    type PrepaintState = DivPrepaintState;

    fn id(&self) -> Option<ElementId> {
        self.id.clone()
    }

    fn request_layout(
        &mut self,
        _id: Option<&GlobalElementId>,
        window: &mut Window,
        cx: &mut App,
    ) -> (LayoutId, Self::RequestLayoutState) {
        let base_style = Style::from_refinement_take(&mut self.style);

        if self.children.is_empty() {
            let layout_id = window.request_layout(&base_style, &[]);
            return (
                layout_id,
                DivLayoutState {
                    layout_id,
                    resolved_base_style: base_style,
                    pushed_text_style: None,
                    pushed_font_features: None,
                    pushed_font_weight: None,
                },
            );
        }

        let modifies_text_style = base_style.text_color.is_some()
            || base_style.font_size.is_some()
            || base_style.font_family.is_some()
            || base_style.underline.is_some()
            || base_style.white_space.is_some()
            || base_style.line_height.is_some();
        let pushed_text_style = if modifies_text_style {
            let mut ts = window.text_style_ref().clone();
            if let Some(c) = base_style.text_color {
                ts.color = c;
            }
            if let Some(sz) = base_style.font_size {
                ts.font_size = sz;
            }
            if let Some(fam) = &base_style.font_family {
                ts.font_family = Some(fam.clone());
            }
            if let Some(ul) = base_style.underline {
                ts.underline = Some(ul);
            }
            if let Some(ws) = base_style.white_space {
                ts.white_space = ws;
            }
            if let Some(lh) = base_style.line_height {
                ts.line_height = Some(lh);
            }
            Some(ts)
        } else {
            None
        };
        let pushed_font_features = base_style.font_features.clone();
        let pushed_font_weight = base_style.font_weight;

        let mark = window.begin_child_layouts();
        let mut layout_children = |win: &mut Window| {
            for child in &mut self.children {
                let lid = child.request_layout(win, cx);
                win.push_child_layout(lid);
            }
        };
        let mut with_weight = |win: &mut Window| {
            if let Some(fw) = pushed_font_weight {
                win.with_font_weight(fw, &mut layout_children);
            } else {
                layout_children(win);
            }
        };
        let mut with_features = |win: &mut Window| {
            if let Some(ff) = pushed_font_features.clone() {
                win.with_font_features(ff, &mut with_weight);
            } else {
                with_weight(win);
            }
        };
        if let Some(ts) = pushed_text_style.clone() {
            window.with_text_style(ts, &mut with_features);
        } else {
            with_features(window);
        }

        let layout_id = window.finish_child_layouts(mark, &base_style);
        (
            layout_id,
            DivLayoutState {
                layout_id,
                resolved_base_style: base_style,
                pushed_text_style,
                pushed_font_features,
                pushed_font_weight,
            },
        )
    }

    fn prepaint(
        &mut self,
        id: Option<&GlobalElementId>,
        bounds: Bounds<Pixels>,
        req: &mut Self::RequestLayoutState,
        window: &mut Window,
        cx: &mut App,
    ) -> Self::PrepaintState {
        let scroll_x = req.resolved_base_style.overflow.x == Overflow::Scroll;
        let scroll_y = req.resolved_base_style.overflow.y == Overflow::Scroll;
        let is_scrollable = scroll_x || scroll_y;
        let clip_x = req.resolved_base_style.overflow.x != Overflow::Visible;
        let clip_y = req.resolved_base_style.overflow.y != Overflow::Visible;
        let is_inert = self.inert || window.is_inert();
        let id_hash = id.map(GlobalElementId::stable_hash);

        let (element_key, hitbox_id, dispatch_node, registered_focus, pushed_a11y_key) = if is_inert
            || (self.interactive.is_none()
                && req.resolved_base_style.cursor_style.is_none()
                && !is_scrollable)
        {
            (id_hash, None, None, false, false)
        } else {
            let (hitbox_behavior, has_interactive_hitbox, has_interactive_dispatch) =
                if let Some(inter) = self.interactive.as_deref() {
                    let hb = inter.hitbox_behavior != HitboxBehavior::Normal
                        || inter.hover_style.is_some()
                        || inter.active_style.is_some()
                        || inter.focus_handle.is_some()
                        || inter.pointer_focus_id.is_some()
                        || !inter.mouse_down.is_empty()
                        || !inter.mouse_up.is_empty()
                        || !inter.mouse_move.is_empty()
                        || !inter.click.is_empty()
                        || !inter.hover.is_empty()
                        || !inter.scroll.is_empty()
                        || inter.drag_start.is_some()
                        || !inter.drop.is_empty()
                        || !inter.drop_files.is_empty()
                        || !inter.touch.is_empty()
                        || !inter.magnify.is_empty();
                    let disp = hb
                        || inter.key_context.is_some()
                        || !inter.key_down.is_empty()
                        || !inter.key_up.is_empty()
                        || !inter.text_input.is_empty()
                        || !inter.ime_preedit.is_empty()
                        || !inter.focus_change.is_empty()
                        || !inter.actions.is_empty();
                    (inter.hitbox_behavior, hb, disp)
                } else {
                    (HitboxBehavior::Normal, false, false)
                };

            let needs_hitbox = has_interactive_hitbox
                || req.resolved_base_style.cursor_style.is_some()
                || is_scrollable;
            let needs_dispatch_node = has_interactive_dispatch || needs_hitbox;

            let parent_dispatch = window.current_dispatch_node();
            let dispatch_node = needs_dispatch_node.then(|| window.push_dispatch_node());
            let element_key = id_hash.or_else(|| {
                dispatch_node.map(|_| window.next_anonymous_element_key(parent_dispatch))
            });

            // Register focus node if `.track_focus` was set.
            let focus_id = self
                .interactive
                .as_deref()
                .and_then(|i| i.focus_handle.as_ref())
                .map(|fh| {
                    window.register_focus(fh);
                    fh.id
                });
            let registered_focus = focus_id.is_some();

            let hitbox_id = if needs_hitbox {
                Some(window.insert_hitbox(
                    bounds,
                    hitbox_behavior,
                    req.resolved_base_style.cursor_style,
                    dispatch_node,
                    element_key,
                ))
            } else {
                None
            };

            // Emit hierarchical AccessKit semantic node with stable key derived from element identity.
            let pushed_a11y_key = if let Some(inter) = self.interactive.as_deref_mut()
                && let Some(a11y) = inter.a11y.take()
            {
                let on_click: Option<A11yClickHandler> = if let Some(handler) = a11y.on_click {
                    Some(handler)
                } else if !inter.click.is_empty() {
                    let click_handlers = inter.click.clone();
                    let center = Point::new(
                        Pixels(bounds.origin.x.0 + bounds.size.width.0 * 0.5),
                        Pixels(bounds.origin.y.0 + bounds.size.height.0 * 0.5),
                    );
                    Some(Rc::new(move |win: &mut Window, app: &mut App| {
                        let ev = ClickEvent {
                            position: center,
                            modifiers: gedk_platform::Modifiers::empty(),
                            click_count: 1,
                        };
                        for cb in &click_handlers {
                            cb(&ev, DispatchPhase::Bubble, win, app);
                        }
                    }))
                } else {
                    None
                };
                let parent_key = window.current_accessibility_parent();
                let a11y_key = a11y
                    .explicit_key
                    .unwrap_or_else(|| window.next_accessibility_key(id_hash, focus_id, a11y.role));
                window.push_accessibility_node(AccessibilityNodeSpec {
                    key: a11y_key,
                    parent_key,
                    role: a11y.role,
                    name: a11y.name,
                    description: a11y.description,
                    value: a11y.value,
                    tooltip: a11y.tooltip,
                    bounds,
                    focus_id,
                    disabled: a11y.disabled,
                    hidden: a11y.hidden,
                    modal: a11y.modal,
                    busy: a11y.busy,
                    live: a11y.live,
                    read_only: a11y.read_only,
                    checked: a11y.checked,
                    selected: a11y.selected,
                    expanded: a11y.expanded,
                    numeric_value: a11y.numeric,
                    labelled_by: a11y.labelled_by,
                    described_by: a11y.described_by,
                    active_descendant: a11y.active_descendant,
                    text: None,
                    on_click,
                    on_set_value: a11y.on_set_value,
                    on_set_numeric_value: a11y.on_set_numeric_value,
                    on_increment: a11y.on_increment,
                    on_decrement: a11y.on_decrement,
                });
                window.push_accessibility_parent(a11y_key);
                true
            } else {
                false
            };

            // Attach listeners & metadata onto the dispatch node by moving Vecs (zero clones).
            if let Some(dispatch_node) = dispatch_node {
                let node = window.dispatch_node_mut(dispatch_node);
                node.element_key = element_key;
                node.bounds = bounds;
                node.hitbox_id = hitbox_id;
                node.focus_id = focus_id;
                if let Some(inter) = self.interactive.as_deref_mut() {
                    node.pointer_focus_id = inter.pointer_focus_id;
                    node.key_context = inter.key_context.take();
                    node.mouse_down = std::mem::take(&mut inter.mouse_down);
                    node.mouse_up = std::mem::take(&mut inter.mouse_up);
                    node.mouse_move = std::mem::take(&mut inter.mouse_move);
                    node.click = std::mem::take(&mut inter.click);
                    node.hover = std::mem::take(&mut inter.hover);
                    node.scroll = std::mem::take(&mut inter.scroll);
                    node.key_down = std::mem::take(&mut inter.key_down);
                    node.key_up = std::mem::take(&mut inter.key_up);
                    node.drag_start = inter.drag_start.take();
                    node.drop = std::mem::take(&mut inter.drop);
                    node.drop_files = std::mem::take(&mut inter.drop_files);
                    node.touch = std::mem::take(&mut inter.touch);
                    node.magnify = std::mem::take(&mut inter.magnify);
                    node.text_input = std::mem::take(&mut inter.text_input);
                    node.ime_preedit = std::mem::take(&mut inter.ime_preedit);
                    node.focus_change = std::mem::take(&mut inter.focus_change);
                    node.actions = std::mem::take(&mut inter.actions);
                }

                // Built-in wheel scrolling & interactive scrollbar drag respecting per-axis
                // Overflow::Scroll settings and optional ScrollHandle.
                if is_scrollable && let Some(scroll_key) = element_key {
                    let content_sz = window.content_size(req.layout_id);
                    let max_x = if scroll_x {
                        (content_sz.width.0 - bounds.size.width.0).max(0.0)
                    } else {
                        0.0
                    };
                    let max_y = if scroll_y {
                        (content_sz.height.0 - bounds.size.height.0).max(0.0)
                    } else {
                        0.0
                    };
                    let max_offset = Point::new(px(max_x), px(max_y));
                    let handle_opt = self
                        .interactive
                        .as_deref()
                        .and_then(|i| i.scroll_handle.clone());
                    let show_bars = !self
                        .interactive
                        .as_deref()
                        .is_some_and(|i| i.hide_scrollbars);
                    if let Some(handle) = &handle_opt {
                        let synced = handle.update_layout(bounds.size, content_sz, max_offset);
                        window.set_scroll_offset(scroll_key, synced);
                        window.track_scroll_handle(handle);
                    }
                    let raw_off = window.scroll_offset(scroll_key);
                    let rendered_offset = Point::new(
                        if scroll_x { raw_off.x } else { px(0.0) },
                        if scroll_y { raw_off.y } else { px(0.0) },
                    );
                    window.dispatch_node_mut(dispatch_node).scroll_container =
                        Some(crate::dispatch::ScrollContainerInfo {
                            scroll_key,
                            scroll_x,
                            scroll_y,
                            rendered_offset,
                            max_offset,
                            scroll_handle: handle_opt.clone(),
                        });
                    let handle_for_wheel = handle_opt.clone();
                    let scroll_listener: ScrollListener =
                        Rc::new(move |ev: &ScrollWheelEvent, phase, win, _app| {
                            if phase == DispatchPhase::Bubble && !win.is_event_consumed() {
                                let raw = ev.delta.pixel_delta(px(24.0));
                                let shift_horiz = ev
                                    .modifiers
                                    .contains(gedk_platform::Modifiers::SHIFT);
                                let (mut dx, mut dy) = (raw.x.0, raw.y.0);
                                if scroll_x
                                    && (!scroll_y || shift_horiz)
                                    && dx.abs() < 1e-4
                                    && dy.abs() > 0.0
                                {
                                    dx = dy;
                                    dy = 0.0;
                                }
                                if !scroll_x {
                                    dx = 0.0;
                                }
                                if !scroll_y {
                                    dy = 0.0;
                                }
                                if (dx != 0.0 || dy != 0.0)
                                    && win.scroll_by(
                                        scroll_key,
                                        Point::new(px(dx), px(dy)),
                                        max_offset,
                                    )
                                {
                                    if let Some(h) = &handle_for_wheel {
                                        h.set_offset(win.scroll_offset(scroll_key));
                                    }
                                    win.mark_event_consumed();
                                }
                            }
                        });
                    window
                        .dispatch_node_mut(dispatch_node)
                        .scroll
                        .push(scroll_listener);

                    // Interactive scrollbar click & thumb drag (when scrollbars are shown and
                    // content overflows).
                    if show_bars && (max_y > 0.5 || max_x > 0.5) {
                        let has_v = scroll_y && max_y > 0.5;
                        let has_h = scroll_x && max_x > 0.5;
                        let handle_down = handle_opt.clone();
                        let down_listener: MouseDownListener =
                            Rc::new(move |ev: &MouseDownEvent, phase, win, _app| {
                                if phase != DispatchPhase::Capture || ev.button != MouseButton::Left
                                {
                                    return;
                                }
                                let cur = win.scroll_offset(scroll_key);
                                if has_v
                                    && let Some((track, thumb)) =
                                        crate::scroll::vertical_scrollbar_rects(
                                            bounds,
                                            content_sz.height.0,
                                            cur.y.0,
                                            has_h,
                                        )
                                    && ev.position.x.0 >= track.x - 2.0
                                    && ev.position.x.0 <= track.x + track.width + 2.0
                                    && ev.position.y.0 >= track.y
                                    && ev.position.y.0 <= track.y + track.height
                                {
                                    let new_y = crate::scroll::pointer_to_scroll_offset(
                                        ev.position.y.0,
                                        track.y,
                                        track.height,
                                        thumb.height,
                                        max_y,
                                    );
                                    let next = Point::new(cur.x, px(new_y));
                                    win.set_scroll_offset(scroll_key, next);
                                    if let Some(h) = &handle_down {
                                        h.set_offset(next);
                                    }
                                    win.capture_pointer_with_on_cancel(|_, _| {});
                                    win.begin_scrollbar_drag(scroll_key, true);
                                    win.stop_propagation();
                                    return;
                                }
                                if has_h
                                    && let Some((track, thumb)) =
                                        crate::scroll::horizontal_scrollbar_rects(
                                            bounds,
                                            content_sz.width.0,
                                            cur.x.0,
                                            has_v,
                                        )
                                    && ev.position.y.0 >= track.y - 2.0
                                    && ev.position.y.0 <= track.y + track.height + 2.0
                                    && ev.position.x.0 >= track.x
                                    && ev.position.x.0 <= track.x + track.width
                                {
                                    let new_x = crate::scroll::pointer_to_scroll_offset(
                                        ev.position.x.0,
                                        track.x,
                                        track.width,
                                        thumb.width,
                                        max_x,
                                    );
                                    let next = Point::new(px(new_x), cur.y);
                                    win.set_scroll_offset(scroll_key, next);
                                    if let Some(h) = &handle_down {
                                        h.set_offset(next);
                                    }
                                    win.capture_pointer_with_on_cancel(|_, _| {});
                                    win.begin_scrollbar_drag(scroll_key, false);
                                    win.stop_propagation();
                                }
                            });
                        let handle_move = handle_opt.clone();
                        let move_listener: MouseMoveListener =
                            Rc::new(move |ev: &MouseMoveEvent, phase, win, _app| {
                                if phase != DispatchPhase::Bubble
                                    || ev.pressed_button != Some(MouseButton::Left)
                                {
                                    return;
                                }
                                let Some(is_v) = win.scrollbar_drag_axis(scroll_key) else {
                                    return;
                                };
                                let cur = win.scroll_offset(scroll_key);
                                if is_v {
                                    if let Some((track, thumb)) =
                                        crate::scroll::vertical_scrollbar_rects(
                                            bounds,
                                            content_sz.height.0,
                                            cur.y.0,
                                            has_h,
                                        )
                                    {
                                        let new_y = crate::scroll::pointer_to_scroll_offset(
                                            ev.position.y.0,
                                            track.y,
                                            track.height,
                                            thumb.height,
                                            max_y,
                                        );
                                        let next = Point::new(cur.x, px(new_y));
                                        win.set_scroll_offset(scroll_key, next);
                                        if let Some(h) = &handle_move {
                                            h.set_offset(next);
                                        }
                                        win.stop_propagation();
                                    }
                                } else if let Some((track, thumb)) =
                                    crate::scroll::horizontal_scrollbar_rects(
                                        bounds,
                                        content_sz.width.0,
                                        cur.x.0,
                                        has_v,
                                    )
                                {
                                    let new_x = crate::scroll::pointer_to_scroll_offset(
                                        ev.position.x.0,
                                        track.x,
                                        track.width,
                                        thumb.width,
                                        max_x,
                                    );
                                    let next = Point::new(px(new_x), cur.y);
                                    win.set_scroll_offset(scroll_key, next);
                                    if let Some(h) = &handle_move {
                                        h.set_offset(next);
                                    }
                                    win.stop_propagation();
                                }
                            });
                        let node_mut = window.dispatch_node_mut(dispatch_node);
                        node_mut.mouse_down.push(down_listener);
                        node_mut.mouse_move.push(move_listener);
                    }
                }
            }

            (
                element_key,
                hitbox_id,
                dispatch_node,
                registered_focus,
                pushed_a11y_key,
            )
        };

        let content_size = if is_scrollable {
            window.content_size(req.layout_id)
        } else {
            bounds.size
        };
        let scroll_off = if is_scrollable && let Some(k) = element_key {
            let raw = window.scroll_offset(k);
            Point::new(
                if scroll_x { raw.x } else { px(0.0) },
                if scroll_y { raw.y } else { px(0.0) },
            )
        } else {
            Point::ZERO
        };

        if !self.children.is_empty() {
            let child_origin = Point::new(
                Pixels(bounds.origin.x.0 - scroll_off.x.0),
                Pixels(bounds.origin.y.0 - scroll_off.y.0),
            );

            let prepaint_children = |win: &mut Window| {
                win.with_inert(self.inert, |win| {
                    if let Some(ts) = req.pushed_text_style.clone() {
                        win.with_text_style(ts, |win| {
                            for child in &mut self.children {
                                child.prepaint_with_origin(child_origin, win, cx);
                            }
                        });
                    } else {
                        for child in &mut self.children {
                            child.prepaint_with_origin(child_origin, win, cx);
                        }
                    }
                });
            };

            window.with_axis_content_mask(bounds, clip_x, clip_y, prepaint_children);
        }

        if pushed_a11y_key {
            window.pop_accessibility_parent();
        }
        if registered_focus {
            window.pop_focus();
        }
        if dispatch_node.is_some() {
            window.pop_dispatch_node();
        }

        let show_scrollbars = is_scrollable
            && !self
                .interactive
                .as_deref()
                .is_some_and(|i| i.hide_scrollbars);

        DivPrepaintState {
            element_key,
            _hitbox_id: hitbox_id,
            _dispatch_node: dispatch_node,
            clip_x,
            clip_y,
            scroll_x,
            scroll_y,
            content_size,
            scroll_offset: scroll_off,
            show_scrollbars,
            inert: is_inert,
        }
    }

    fn paint(
        &mut self,
        _id: Option<&GlobalElementId>,
        bounds: Bounds<Pixels>,
        req: &mut Self::RequestLayoutState,
        prepaint: &mut Self::PrepaintState,
        window: &mut Window,
        cx: &mut App,
    ) {
        // Resolve interactive state styles: base -> focus -> hover -> active.
        // Avoid cloning Style unless an interactive override actually applies.
        let mut refined_style: Option<Style> = None;
        if !prepaint.inert
            && let Some(inter) = self.interactive.as_deref()
        {
            if let Some(fh) = &inter.focus_handle
                && fh.is_focused(window)
                && let Some(fs) = &inter.focus_style
            {
                refined_style
                    .get_or_insert_with(|| req.resolved_base_style.clone())
                    .refine(fs);
            }
            if let Some(key) = prepaint.element_key {
                if window.is_element_hovered(key)
                    && let Some(hs) = &inter.hover_style
                {
                    refined_style
                        .get_or_insert_with(|| req.resolved_base_style.clone())
                        .refine(hs);
                }
                if window.is_element_active(key)
                    && let Some(as_) = &inter.active_style
                {
                    refined_style
                        .get_or_insert_with(|| req.resolved_base_style.clone())
                        .refine(as_);
                }
            }
        }
        let style = refined_style.as_ref().unwrap_or(&req.resolved_base_style);

        let opacity = style.opacity;
        if opacity <= 0.001 || bounds.is_empty() {
            return;
        }

        // 1. Paint outer drop shadows behind the quad.
        let radii = style.corner_radii.to_scene();
        let rect = bounds.to_rect();
        for shadow in &style.box_shadow {
            if shadow.inset {
                continue;
            }
            let s_bounds = Rect::new(
                bounds.origin.x.0 + shadow.offset.x.0 - shadow.spread_radius.0,
                bounds.origin.y.0 + shadow.offset.y.0 - shadow.spread_radius.0,
                (bounds.size.width.0 + shadow.spread_radius.0 * 2.0).max(0.0),
                (bounds.size.height.0 + shadow.spread_radius.0 * 2.0).max(0.0),
            );
            window.scene_mut().insert_shadow(
                s_bounds,
                radii,
                shadow.color.opacity(opacity).to_array(),
                shadow.blur_radius.0,
            );
        }

        // 2. Paint rounded/bordered quad if background or border is present.
        let bg_fill = if let Some(fill) = style.background_fill {
            Some(fill.to_scene(opacity))
        } else {
            style
                .background
                .filter(|c| c.a > 0.0)
                .map(|c| gedk_platform::QuadBackground::Solid(c.opacity(opacity).to_array()))
        };
        let bw = style.border_widths;
        let has_border = style.border_color.is_some_and(|c| c.a > 0.0)
            && (bw.top.0 > 0.0 || bw.right.0 > 0.0 || bw.bottom.0 > 0.0 || bw.left.0 > 0.0);
        if bg_fill.is_some() || has_border {
            let bc = style
                .border_color
                .map(|c| c.opacity(opacity).to_array())
                .unwrap_or([0.0, 0.0, 0.0, 0.0]);
            window.scene_mut().insert_quad_ex(
                rect,
                bg_fill.unwrap_or(gedk_platform::QuadBackground::Solid([0.0; 4])),
                bc,
                radii,
                bw.to_scene(),
                style.border_style.to_scene(),
            );
        }

        // 2b. Paint inset shadows over the element background, clipped to the element's rounded box.
        for shadow in &style.box_shadow {
            if !shadow.inset {
                continue;
            }
            let spread = shadow.spread_radius.0;
            let hole_bounds = Rect::new(
                bounds.origin.x.0 + shadow.offset.x.0 + spread,
                bounds.origin.y.0 + shadow.offset.y.0 + spread,
                (bounds.size.width.0 - spread * 2.0).max(0.0),
                (bounds.size.height.0 - spread * 2.0).max(0.0),
            );
            let hole_radii = gedk_platform::Corners {
                top_left: (radii.top_left - spread).max(0.0),
                top_right: (radii.top_right - spread).max(0.0),
                bottom_right: (radii.bottom_right - spread).max(0.0),
                bottom_left: (radii.bottom_left - spread).max(0.0),
            };
            window.scene_mut().insert_shadow_ex(
                rect,
                radii,
                hole_bounds,
                hole_radii,
                shadow.color.opacity(opacity).to_array(),
                shadow.blur_radius.0,
                true,
            );
        }

        if self.children.is_empty() {
            return;
        }

        // 3. Propagate text style / font features / font weight updates ONLY when set on this Div.
        let child_text_style =
            if refined_style.is_some() || (opacity < 1.0 && style.text_color.is_some()) {
                let modifies = style.text_color.is_some()
                    || style.font_size.is_some()
                    || style.font_family.is_some()
                    || style.underline.is_some()
                    || style.white_space.is_some()
                    || style.line_height.is_some();
                if modifies {
                    let mut ts = window.text_style_ref().clone();
                    if let Some(c) = style.text_color {
                        ts.color = c.opacity(opacity);
                    }
                    if let Some(sz) = style.font_size {
                        ts.font_size = sz;
                    }
                    if let Some(fam) = &style.font_family {
                        ts.font_family = Some(fam.clone());
                    }
                    if let Some(ul) = style.underline {
                        ts.underline = Some(ul);
                    }
                    if let Some(ws) = style.white_space {
                        ts.white_space = ws;
                    }
                    if let Some(lh) = style.line_height {
                        ts.line_height = Some(lh);
                    }
                    Some(ts)
                } else {
                    None
                }
            } else {
                req.pushed_text_style.take()
            };
        let child_font_features = if refined_style.is_some() {
            style.font_features.clone()
        } else {
            req.pushed_font_features.take()
        };
        let child_font_weight = if refined_style.is_some() {
            style.font_weight
        } else {
            req.pushed_font_weight
        };

        let paint_children = |win: &mut Window| {
            let mut run_children = |win: &mut Window| {
                for child in &mut self.children {
                    child.paint(win, cx);
                }
            };
            let mut with_weight = |win: &mut Window| {
                if let Some(fw) = child_font_weight {
                    win.with_font_weight(fw, &mut run_children);
                } else {
                    run_children(win);
                }
            };
            let with_features = |win: &mut Window| {
                if let Some(ff) = child_font_features {
                    win.with_font_features(ff, &mut with_weight);
                } else {
                    with_weight(win);
                }
            };
            if let Some(ts) = child_text_style {
                win.with_text_style(ts, with_features);
            } else {
                with_features(win);
            }
        };

        window.with_axis_content_mask(bounds, prepaint.clip_x, prepaint.clip_y, paint_children);

        if prepaint.show_scrollbars {
            let theme = window.theme(cx);
            crate::scroll::paint_scrollbars(
                window,
                &theme,
                bounds,
                prepaint.content_size,
                prepaint.scroll_offset,
                prepaint.scroll_x,
                prepaint.scroll_y,
            );
        }
    }
}
