//! overlay and virtualized list elements: [`Anchored`] (`anchored()`), [`Deferred`]
//! (`deferred()`), and [`UniformList`] (`uniform_list()`).

use std::ops::Range;

use crate::app::App;
use crate::element::{AnyElement, Element, ElementId, GlobalElementId, IntoElement};
use crate::geometry::{Bounds, Length, Pixels, Point, point, px, size};
use crate::layout::LayoutId;
use crate::style::{Overflow, ParentElement, Position, Style, StyleRefinement, Styled};
use crate::window::{DeferredLayer, Window};

/// Corner of an [`Anchored`] element snapped to its anchor position.
#[derive(Debug, Copy, Clone, PartialEq, Eq, Default)]
pub enum AnchorCorner {
    #[default]
    TopLeft,
    TopRight,
    BottomLeft,
    BottomRight,
}

/// Constructs an [`Anchored`] positioning element (for popovers, menus, and tooltips).
pub fn anchored() -> Anchored {
    Anchored {
        position: point(px(0.0), px(0.0)),
        anchor: AnchorCorner::TopLeft,
        snap_to_window_margin: None,
        children: Vec::new(),
    }
}

/// Overlay positioning element placing children at a screen position with optional viewport clamping.
pub struct Anchored {
    position: Point<Pixels>,
    anchor: AnchorCorner,
    snap_to_window_margin: Option<Pixels>,
    children: Vec<AnyElement>,
}

impl Anchored {
    pub fn position(mut self, position: Point<Pixels>) -> Self {
        self.position = position;
        self
    }

    pub fn anchor(mut self, anchor: AnchorCorner) -> Self {
        self.anchor = anchor;
        self
    }

    pub fn snap_to_window_with_margin(mut self, margin: Pixels) -> Self {
        self.snap_to_window_margin = Some(margin);
        self
    }
}

impl ParentElement for Anchored {
    fn child(mut self, child: impl IntoElement) -> Self {
        self.children.push(child.into_any_element());
        self
    }

    fn children(mut self, children: impl IntoIterator<Item = impl IntoElement>) -> Self {
        self.children
            .extend(children.into_iter().map(IntoElement::into_any_element));
        self
    }
}

impl Element for Anchored {
    type RequestLayoutState = Vec<LayoutId>;
    type PrepaintState = Point<Pixels>;

    fn id(&self) -> Option<ElementId> {
        None
    }

    fn request_layout(
        &mut self,
        _id: Option<&GlobalElementId>,
        window: &mut Window,
        cx: &mut App,
    ) -> (LayoutId, Self::RequestLayoutState) {
        let mut child_ids = Vec::with_capacity(self.children.len());
        for child in &mut self.children {
            child_ids.push(child.request_layout(window, cx));
        }
        let style = Style {
            position: Position::Absolute,
            ..Style::default()
        };
        let lid = window.request_layout(&style, &child_ids);
        (lid, child_ids)
    }

    fn prepaint(
        &mut self,
        _id: Option<&GlobalElementId>,
        bounds: Bounds<Pixels>,
        _req: &mut Self::RequestLayoutState,
        window: &mut Window,
        cx: &mut App,
    ) -> Self::PrepaintState {
        let mut origin = match self.anchor {
            AnchorCorner::TopLeft => self.position,
            AnchorCorner::TopRight => point(self.position.x - bounds.size.width, self.position.y),
            AnchorCorner::BottomLeft => {
                point(self.position.x, self.position.y - bounds.size.height)
            }
            AnchorCorner::BottomRight => point(
                self.position.x - bounds.size.width,
                self.position.y - bounds.size.height,
            ),
        };
        if let Some(margin) = self.snap_to_window_margin {
            let vp = window.viewport_size();
            let max_x = (vp.width.0 - bounds.size.width.0 - margin.0).max(margin.0);
            let max_y = (vp.height.0 - bounds.size.height.0 - margin.0).max(margin.0);
            origin.x = px(origin.x.0.clamp(margin.0, max_x));
            origin.y = px(origin.y.0.clamp(margin.0, max_y));
        }
        for child in &mut self.children {
            child.prepaint_with_origin(origin, window, cx);
        }
        origin
    }

    fn paint(
        &mut self,
        _id: Option<&GlobalElementId>,
        _bounds: Bounds<Pixels>,
        _req: &mut Self::RequestLayoutState,
        _prepaint: &mut Self::PrepaintState,
        window: &mut Window,
        cx: &mut App,
    ) {
        for child in &mut self.children {
            child.paint(window, cx);
        }
    }
}

/// Wraps `child` in a [`Deferred`] element painted in priority order on top of normal content.
pub fn deferred(child: impl IntoElement) -> Deferred {
    Deferred {
        child: Some(child.into_any_element()),
        priority: 0,
    }
}

/// Element whose child is painted at a higher stacking priority (e.g., dropdowns, modals).
pub struct Deferred {
    child: Option<AnyElement>,
    priority: usize,
}

impl Deferred {
    pub fn with_priority(mut self, priority: usize) -> Self {
        self.priority = priority;
        self
    }

    pub fn priority(&self) -> usize {
        self.priority
    }
}

impl Element for Deferred {
    type RequestLayoutState = ();
    type PrepaintState = DeferredLayer;

    fn id(&self) -> Option<ElementId> {
        None
    }

    fn request_layout(
        &mut self,
        _id: Option<&GlobalElementId>,
        window: &mut Window,
        cx: &mut App,
    ) -> (LayoutId, Self::RequestLayoutState) {
        let lid = if let Some(child) = &mut self.child {
            child.request_layout(window, cx)
        } else {
            window.request_layout(&Style::default(), &[])
        };
        (lid, ())
    }

    fn prepaint(
        &mut self,
        _id: Option<&GlobalElementId>,
        bounds: Bounds<Pixels>,
        _req: &mut Self::RequestLayoutState,
        window: &mut Window,
        cx: &mut App,
    ) -> DeferredLayer {
        // Hitboxes registered by the child stack in this layer, so hit testing matches the
        // order in which the deferred paint queue draws it. The queue paints outside every
        // clip of the surrounding tree, such as a scrolling dialog body, so the child
        // prepaints outside them too and its hitboxes clip where its pixels do.
        let outer = window.push_deferred_layer(self.priority);
        let layer = window.deferred_layer();
        if let Some(child) = &mut self.child {
            window.with_root_content_mask(|window| {
                child.prepaint_with_origin(bounds.origin, window, cx);
            });
        }
        window.restore_deferred_layer(outer);
        layer
    }

    fn paint(
        &mut self,
        _id: Option<&GlobalElementId>,
        _bounds: Bounds<Pixels>,
        _req: &mut Self::RequestLayoutState,
        layer: &mut DeferredLayer,
        window: &mut Window,
        _cx: &mut App,
    ) {
        if let Some(child) = self.child.take() {
            window.push_deferred_paint(*layer, child);
        }
    }
}

type UniformListRenderFn = Box<dyn FnMut(Range<usize>, &mut Window, &mut App) -> Vec<AnyElement>>;

/// Constructs a virtualized constant-row-height list element.
///
/// Supports built-in mouse-wheel scrolling, optional [`crate::ScrollHandle`] attachment via
/// [`UniformList::track_scroll`], and an automatic interactive vertical scrollbar when items
/// overflow the viewport.
pub fn uniform_list<R: IntoElement>(
    id: impl Into<ElementId>,
    item_count: usize,
    mut render_range: impl FnMut(Range<usize>, &mut Window, &mut App) -> Vec<R> + 'static,
) -> UniformList {
    UniformList {
        id: id.into(),
        item_count,
        item_extent: px(24.0),
        explicit_scroll_offset: None,
        scroll_handle: None,
        hide_scrollbars: false,
        scrollbar_colors: None,
        style: StyleRefinement::default(),
        render_range: Box::new(move |range, window, cx| {
            render_range(range, window, cx)
                .into_iter()
                .map(IntoElement::into_any_element)
                .collect()
        }),
    }
}

/// Virtualized fixed-height vertical list rendering only visible items within the viewport.
pub struct UniformList {
    id: ElementId,
    item_count: usize,
    item_extent: Pixels,
    explicit_scroll_offset: Option<Pixels>,
    scroll_handle: Option<crate::scroll::ScrollHandle>,
    hide_scrollbars: bool,
    scrollbar_colors: Option<(crate::color::Rgba, crate::color::Rgba)>,
    style: StyleRefinement,
    render_range: UniformListRenderFn,
}

impl UniformList {
    pub fn item_height(mut self, height: Pixels) -> Self {
        self.item_extent = px(height.0.max(1.0));
        self
    }

    /// Manually pins the vertical scroll offset for this frame (overrides built-in wheel state).
    pub fn scroll_offset(mut self, offset: Pixels) -> Self {
        self.explicit_scroll_offset = Some(px(offset.0.max(0.0)));
        self
    }

    /// Attaches a programmatic [`crate::ScrollHandle`] for reading and controlling scroll offset
    /// (`scroll_to_item`, `scroll_to_top`, `scroll_to_bottom`, etc.).
    pub fn track_scroll(mut self, handle: &crate::scroll::ScrollHandle) -> Self {
        self.scroll_handle = Some(handle.clone());
        self
    }

    /// Hides the automatic vertical scrollbar overlay.
    pub fn hide_scrollbars(mut self) -> Self {
        self.hide_scrollbars = true;
        self
    }

    /// Draws the scrollbar in these colours instead of the theme's, for a list on a surface that
    /// the theme does not know.
    pub fn scrollbar_colors(
        mut self,
        track: crate::color::Rgba,
        thumb: crate::color::Rgba,
    ) -> Self {
        self.scrollbar_colors = Some((track, thumb));
        self
    }
}

impl Styled for UniformList {
    fn style(&mut self) -> &mut StyleRefinement {
        &mut self.style
    }
}

pub struct UniformListPrepaint {
    items: Vec<AnyElement>,
    content_height: f32,
    scroll_y: f32,
    show_scrollbar: bool,
}

impl Element for UniformList {
    type RequestLayoutState = Style;
    type PrepaintState = UniformListPrepaint;

    fn id(&self) -> Option<ElementId> {
        Some(self.id.clone())
    }

    fn request_layout(
        &mut self,
        _id: Option<&GlobalElementId>,
        window: &mut Window,
        _cx: &mut App,
    ) -> (LayoutId, Self::RequestLayoutState) {
        let mut style = Style::from_refinement(&self.style);
        style.overflow = Point::new(Overflow::Hidden, Overflow::Hidden);
        let lid = window.request_layout(&style, &[]);
        (lid, style)
    }

    fn prepaint(
        &mut self,
        id: Option<&GlobalElementId>,
        bounds: Bounds<Pixels>,
        _req: &mut Self::RequestLayoutState,
        window: &mut Window,
        cx: &mut App,
    ) -> Self::PrepaintState {
        let row_h = self.item_extent.0.max(1.0);
        let total_h = self.item_count as f32 * row_h;
        let max_y = (total_h - bounds.size.height.0).max(0.0);
        let content_sz = size(bounds.size.width, px(total_h));
        let scroll_key = id.map(GlobalElementId::stable_hash);

        let scroll_y = if let Some(explicit) = self.explicit_scroll_offset {
            let clamped = explicit.0.clamp(0.0, max_y);
            if let Some(h) = &self.scroll_handle {
                h.update_layout(bounds.size, content_sz, Point::new(px(0.0), px(max_y)));
                h.set_offset(Point::new(px(0.0), px(clamped)));
                window.track_scroll_handle(h);
            }
            if let Some(k) = scroll_key {
                window.set_scroll_offset(k, Point::new(px(0.0), px(clamped)));
            }
            clamped
        } else if let Some(h) = &self.scroll_handle {
            let synced = h.update_layout(bounds.size, content_sz, Point::new(px(0.0), px(max_y)));
            if let Some(k) = scroll_key {
                window.set_scroll_offset(k, synced);
            }
            window.track_scroll_handle(h);
            synced.y.0
        } else if let Some(k) = scroll_key {
            window.scroll_offset(k).y.0.clamp(0.0, max_y)
        } else {
            0.0
        };

        // Register dispatch node & hitbox for mouse-wheel scrolling and vertical scrollbar drag
        // when not inert and not pinned to an explicit per-frame offset.
        if !window.is_inert()
            && self.explicit_scroll_offset.is_none()
            && let Some(k) = scroll_key
        {
            let dispatch_node = window.push_dispatch_node();
            let max_offset = Point::new(px(0.0), px(max_y));
            {
                let node = window.dispatch_node_mut(dispatch_node);
                node.element_key = Some(k);
                node.bounds = bounds;
                node.scroll_container = Some(crate::dispatch::ScrollContainerInfo {
                    scroll_key: k,
                    scroll_x: false,
                    scroll_y: true,
                    rendered_offset: Point::new(px(0.0), px(scroll_y)),
                    max_offset,
                    scroll_handle: self.scroll_handle.clone(),
                });
            }
            window.insert_hitbox(
                bounds,
                crate::hitbox::HitboxBehavior::Normal,
                None,
                Some(dispatch_node),
                Some(k),
            );
            let handle_wheel = self.scroll_handle.clone();
            let scroll_listener: crate::dispatch::ScrollListener = std::rc::Rc::new(
                move |ev: &crate::dispatch::ScrollWheelEvent, phase, win, _app| {
                    if phase == crate::dispatch::DispatchPhase::Bubble && !win.is_event_consumed() {
                        let raw = ev.delta.pixel_delta(px(row_h.max(24.0)));
                        if raw.y.0.abs() > 0.0
                            && win.scroll_by(k, Point::new(px(0.0), raw.y), max_offset)
                        {
                            if let Some(h) = &handle_wheel {
                                h.set_offset(win.scroll_offset(k));
                            }
                            win.mark_event_consumed();
                        }
                    }
                },
            );
            window
                .dispatch_node_mut(dispatch_node)
                .scroll
                .push(scroll_listener);

            if !self.hide_scrollbars && max_y > 0.5 {
                let handle_down = self.scroll_handle.clone();
                let down_listener: crate::dispatch::MouseDownListener = std::rc::Rc::new(
                    move |ev: &crate::dispatch::MouseDownEvent, phase, win, _app| {
                        if phase != crate::dispatch::DispatchPhase::Capture
                            || ev.button != crate::dispatch::MouseButton::Left
                        {
                            return;
                        }
                        let cur = win.scroll_offset(k);
                        if let Some((track, thumb)) =
                            crate::scroll::vertical_scrollbar_rects(bounds, total_h, cur.y.0, false)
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
                            let next = Point::new(px(0.0), px(new_y));
                            win.set_scroll_offset(k, next);
                            if let Some(h) = &handle_down {
                                h.set_offset(next);
                            }
                            win.capture_pointer_with_on_cancel(|_, _| {});
                            win.begin_scrollbar_drag(k, true);
                            win.stop_propagation();
                        }
                    },
                );
                let handle_move = self.scroll_handle.clone();
                let move_listener: crate::dispatch::MouseMoveListener = std::rc::Rc::new(
                    move |ev: &crate::dispatch::MouseMoveEvent, phase, win, _app| {
                        if phase != crate::dispatch::DispatchPhase::Bubble
                            || ev.pressed_button != Some(crate::dispatch::MouseButton::Left)
                            || win.scrollbar_drag_axis(k).is_none()
                        {
                            return;
                        }
                        let cur = win.scroll_offset(k);
                        if let Some((track, thumb)) =
                            crate::scroll::vertical_scrollbar_rects(bounds, total_h, cur.y.0, false)
                        {
                            let new_y = crate::scroll::pointer_to_scroll_offset(
                                ev.position.y.0,
                                track.y,
                                track.height,
                                thumb.height,
                                max_y,
                            );
                            let next = Point::new(px(0.0), px(new_y));
                            win.set_scroll_offset(k, next);
                            if let Some(h) = &handle_move {
                                h.set_offset(next);
                            }
                            win.stop_propagation();
                        }
                    },
                );
                let node_mut = window.dispatch_node_mut(dispatch_node);
                node_mut.mouse_down.push(down_listener);
                node_mut.mouse_move.push(move_listener);
            }

            if self.item_count == 0 || bounds.size.height.0 <= 0.0 {
                window.pop_dispatch_node();
                return UniformListPrepaint {
                    items: Vec::new(),
                    content_height: total_h,
                    scroll_y,
                    show_scrollbar: false,
                };
            }

            let first = ((scroll_y / row_h).floor() as usize).min(self.item_count);
            let visible_rows = ((bounds.size.height.0 / row_h).ceil() as usize) + 1;
            let last = (first + visible_rows).min(self.item_count);
            let mut items = (self.render_range)(first..last, window, cx);
            window.with_content_mask(bounds, |win| {
                for (i, item) in items.iter_mut().enumerate() {
                    let item_idx = first + i;
                    let lid = item.request_layout(win, cx);
                    let item_avail = size(bounds.size.width, self.item_extent);
                    win.compute_sublayout(lid, item_avail);
                    let y = bounds.origin.y.0 + item_idx as f32 * row_h - scroll_y;
                    item.prepaint_with_origin(point(bounds.origin.x, px(y)), win, cx);
                }
            });
            window.pop_dispatch_node();
            return UniformListPrepaint {
                items,
                content_height: total_h,
                scroll_y,
                show_scrollbar: !self.hide_scrollbars && max_y > 0.5,
            };
        }

        if self.item_count == 0 || bounds.size.height.0 <= 0.0 {
            return UniformListPrepaint {
                items: Vec::new(),
                content_height: total_h,
                scroll_y,
                show_scrollbar: false,
            };
        }
        let first = ((scroll_y / row_h).floor() as usize).min(self.item_count);
        let visible_rows = ((bounds.size.height.0 / row_h).ceil() as usize) + 1;
        let last = (first + visible_rows).min(self.item_count);
        let range = first..last;
        let mut items = (self.render_range)(range, window, cx);
        for (i, item) in items.iter_mut().enumerate() {
            let item_idx = first + i;
            let lid = item.request_layout(window, cx);
            let item_avail = size(bounds.size.width, self.item_extent);
            window.compute_sublayout(lid, item_avail);
            let y = bounds.origin.y.0 + item_idx as f32 * row_h - scroll_y;
            item.prepaint_with_origin(point(bounds.origin.x, px(y)), window, cx);
        }
        UniformListPrepaint {
            items,
            content_height: total_h,
            scroll_y,
            show_scrollbar: !self.hide_scrollbars && max_y > 0.5,
        }
    }

    fn paint(
        &mut self,
        _id: Option<&GlobalElementId>,
        bounds: Bounds<Pixels>,
        _req: &mut Self::RequestLayoutState,
        prepaint: &mut Self::PrepaintState,
        window: &mut Window,
        cx: &mut App,
    ) {
        window.with_content_mask(bounds, |win| {
            for item in &mut prepaint.items {
                item.paint(win, cx);
            }
        });
        if prepaint.show_scrollbar {
            let mut theme = window.theme(cx);
            if let Some((track, thumb)) = self.scrollbar_colors {
                theme.scrollbar_track = track;
                theme.scrollbar_thumb = thumb;
                theme.scrollbar_thumb_hover = thumb;
            }
            crate::scroll::paint_scrollbars(
                window,
                &theme,
                bounds,
                size(bounds.size.width, px(prepaint.content_height)),
                Point::new(px(0.0), px(prepaint.scroll_y)),
                false,
                true,
            );
        }
    }
}

#[allow(dead_code)]
fn _unused_length_marker(_: Length) {}
