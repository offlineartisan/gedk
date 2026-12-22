//! Public programmatic scroll handle (`ScrollHandle`) and shared scrollbar geometry/rendering
//! helpers for scrollable [`crate::Div`] containers and [`crate::UniformList`] views.

use std::cell::RefCell;
use std::rc::Rc;

use gedk_platform::{Corners, QuadBackground, Rect};

use crate::geometry::{Bounds, Pixels, Point, Size, px};
use crate::theme::Theme;
use crate::window::Window;

pub(crate) const SCROLLBAR_THICKNESS: f32 = 8.0;
pub(crate) const SCROLLBAR_MARGIN: f32 = 2.0;
pub(crate) const SCROLLBAR_MIN_THUMB: f32 = 24.0;

#[derive(Debug, Default)]
struct ScrollHandleState {
    offset: Point<Pixels>,
    max_offset: Point<Pixels>,
    viewport_size: Size<Pixels>,
    content_size: Size<Pixels>,
    /// Set once layout has populated `viewport_size`/`max_offset` so pre-first-frame
    /// `set_offset` calls aren't clamped to 0 before the first draw.
    has_layout: bool,
    /// [`ScrollHandle::scroll_to_bottom`] was called since the last layout pass. The next pass
    /// applies it again, so content added in the same update is scrolled into view too.
    follow_bottom: bool,
}

/// Shared handle for reading and programmatically controlling scroll position on a scrollable
/// [`crate::Div`] (via `Div::track_scroll`) or [`crate::UniformList`] (via
/// `UniformList::track_scroll`).
#[derive(Clone, Debug, Default)]
pub struct ScrollHandle {
    state: Rc<RefCell<ScrollHandleState>>,
}

impl ScrollHandle {
    /// Creates a new `ScrollHandle` initialized at offset `(0, 0)`.
    pub fn new() -> Self {
        Self::default()
    }

    /// Returns the current scroll offset in logical pixels (`>= 0`).
    pub fn offset(&self) -> Point<Pixels> {
        self.state.borrow().offset
    }

    /// Sets the scroll offset in logical pixels, clamping to `0..=max_offset` once layout bounds
    /// are known.
    pub fn set_offset(&self, offset: Point<Pixels>) {
        let mut st = self.state.borrow_mut();
        st.follow_bottom = false;
        if st.has_layout {
            st.offset = Point::new(
                px(offset.x.0.clamp(0.0, st.max_offset.x.0)),
                px(offset.y.0.clamp(0.0, st.max_offset.y.0)),
            );
        } else {
            st.offset = Point::new(px(offset.x.0.max(0.0)), px(offset.y.0.max(0.0)));
        }
    }

    /// Adds `delta` to the current scroll offset, returning `true` if the offset actually moved.
    pub fn scroll_by(&self, delta: Point<Pixels>) -> bool {
        let mut st = self.state.borrow_mut();
        let next_x = if st.has_layout {
            (st.offset.x.0 + delta.x.0).clamp(0.0, st.max_offset.x.0)
        } else {
            (st.offset.x.0 + delta.x.0).max(0.0)
        };
        let next_y = if st.has_layout {
            (st.offset.y.0 + delta.y.0).clamp(0.0, st.max_offset.y.0)
        } else {
            (st.offset.y.0 + delta.y.0).max(0.0)
        };
        let changed =
            (next_x - st.offset.x.0).abs() > 1e-4 || (next_y - st.offset.y.0).abs() > 1e-4;
        if changed {
            st.follow_bottom = false;
        }
        st.offset = Point::new(px(next_x), px(next_y));
        changed
    }

    /// Returns the maximum valid scroll offset from the most recent layout pass.
    pub fn max_offset(&self) -> Point<Pixels> {
        self.state.borrow().max_offset
    }

    /// Returns the viewport size from the most recent layout pass.
    pub fn viewport_size(&self) -> Size<Pixels> {
        self.state.borrow().viewport_size
    }

    /// Returns the scrollable content size from the most recent layout pass.
    pub fn content_size(&self) -> Size<Pixels> {
        self.state.borrow().content_size
    }

    /// Scrolls to the top (`y = 0`).
    pub fn scroll_to_top(&self) {
        let mut st = self.state.borrow_mut();
        st.follow_bottom = false;
        st.offset.y = px(0.0);
    }

    /// Scrolls to the bottom (`y = max_offset.y`). Content added in the same update is not
    /// laid out yet, so the next layout pass scrolls to the new bottom.
    pub fn scroll_to_bottom(&self) {
        let mut st = self.state.borrow_mut();
        st.offset.y = st.max_offset.y;
        st.follow_bottom = true;
    }

    /// Minimally scrolls vertically so the item at `item_index` (of uniform height `item_height`)
    /// is visible within the viewport.
    pub fn scroll_to_item(&self, item_index: usize, item_height: Pixels) {
        let h = item_height.0.max(1.0);
        let top = item_index as f32 * h;
        self.scroll_into_view(Bounds::new(
            Point::new(px(0.0), px(top)),
            Size::new(px(1.0), px(h)),
        ));
    }

    /// Minimally scrolls along X and Y so `local_rect` (in content-space coordinates relative to
    /// the top-left of the scrollable content) is visible within the viewport.
    pub fn scroll_into_view(&self, local_rect: Bounds<Pixels>) {
        let mut st = self.state.borrow_mut();
        st.follow_bottom = false;
        let vp_w = st.viewport_size.width.0;
        let vp_h = st.viewport_size.height.0;
        if vp_w > 0.0 {
            let left = local_rect.origin.x.0;
            let right = left + local_rect.size.width.0;
            if left < st.offset.x.0 {
                st.offset.x = px(left.clamp(0.0, st.max_offset.x.0));
            } else if right > st.offset.x.0 + vp_w {
                st.offset.x = px((right - vp_w).clamp(0.0, st.max_offset.x.0));
            }
        }
        if vp_h > 0.0 {
            let top = local_rect.origin.y.0;
            let bottom = top + local_rect.size.height.0;
            if top < st.offset.y.0 {
                st.offset.y = px(top.clamp(0.0, st.max_offset.y.0));
            } else if bottom > st.offset.y.0 + vp_h {
                st.offset.y = px((bottom - vp_h).clamp(0.0, st.max_offset.y.0));
            }
        } else {
            // Before first layout, jump directly to the requested origin.
            st.offset.y = px(local_rect.origin.y.0.max(0.0));
        }
    }

    pub(crate) fn update_layout(
        &self,
        viewport_size: Size<Pixels>,
        content_size: Size<Pixels>,
        max_offset: Point<Pixels>,
    ) -> Point<Pixels> {
        let mut st = self.state.borrow_mut();
        st.viewport_size = viewport_size;
        st.content_size = content_size;
        st.max_offset = max_offset;
        st.has_layout = true;
        if std::mem::take(&mut st.follow_bottom) {
            st.offset.y = max_offset.y;
        }
        st.offset = Point::new(
            px(st.offset.x.0.clamp(0.0, max_offset.x.0)),
            px(st.offset.y.0.clamp(0.0, max_offset.y.0)),
        );
        st.offset
    }
}

/// Computes the minimal signed scroll-offset delta along one axis to bring `[target_start,
/// target_end]` into `[viewport_start, viewport_end]` (`scrollIntoView({ block/inline: "nearest" })`).
///
/// Positive deltas increase the scroll offset (scrolling content toward the start); negative deltas
/// decrease it. Returns `0.0` when the target is already fully inside the viewport or already spans
/// the entire viewport.
pub(crate) fn nearest_scroll_delta(
    target_start: f32,
    target_end: f32,
    viewport_start: f32,
    viewport_end: f32,
) -> f32 {
    if (target_start >= viewport_start && target_end <= viewport_end)
        || (target_start <= viewport_start && target_end >= viewport_end)
    {
        0.0
    } else if target_start < viewport_start && target_end < viewport_end {
        (target_start - viewport_start).max(target_end - viewport_end)
    } else {
        (target_start - viewport_start).min(target_end - viewport_end)
    }
}

/// Computes vertical scrollbar `(track_rect, thumb_rect)` in window logical coordinates.
pub(crate) fn vertical_scrollbar_rects(
    bounds: Bounds<Pixels>,
    content_height: f32,
    scroll_y: f32,
    reserve_corner: bool,
) -> Option<(Rect, Rect)> {
    let vp_h = bounds.size.height.0;
    let max_y = content_height - vp_h;
    if max_y <= 0.5 || vp_h <= SCROLLBAR_THICKNESS + SCROLLBAR_MARGIN * 2.0 {
        return None;
    }
    let corner = if reserve_corner {
        SCROLLBAR_THICKNESS + SCROLLBAR_MARGIN
    } else {
        0.0
    };
    let track_x = bounds.origin.x.0 + bounds.size.width.0 - SCROLLBAR_THICKNESS - SCROLLBAR_MARGIN;
    let track_y = bounds.origin.y.0 + SCROLLBAR_MARGIN;
    let track_h = (vp_h - SCROLLBAR_MARGIN * 2.0 - corner).max(SCROLLBAR_MIN_THUMB);
    let thumb_h =
        ((vp_h / content_height) * track_h).clamp(SCROLLBAR_MIN_THUMB.min(track_h), track_h);
    let travel = (track_h - thumb_h).max(0.0);
    let frac = (scroll_y / max_y).clamp(0.0, 1.0);
    let thumb_y = track_y + travel * frac;
    Some((
        Rect::new(track_x, track_y, SCROLLBAR_THICKNESS, track_h),
        Rect::new(track_x, thumb_y, SCROLLBAR_THICKNESS, thumb_h),
    ))
}

/// Computes horizontal scrollbar `(track_rect, thumb_rect)` in window logical coordinates.
pub(crate) fn horizontal_scrollbar_rects(
    bounds: Bounds<Pixels>,
    content_width: f32,
    scroll_x: f32,
    reserve_corner: bool,
) -> Option<(Rect, Rect)> {
    let vp_w = bounds.size.width.0;
    let max_x = content_width - vp_w;
    if max_x <= 0.5 || vp_w <= SCROLLBAR_THICKNESS + SCROLLBAR_MARGIN * 2.0 {
        return None;
    }
    let corner = if reserve_corner {
        SCROLLBAR_THICKNESS + SCROLLBAR_MARGIN
    } else {
        0.0
    };
    let track_x = bounds.origin.x.0 + SCROLLBAR_MARGIN;
    let track_y = bounds.origin.y.0 + bounds.size.height.0 - SCROLLBAR_THICKNESS - SCROLLBAR_MARGIN;
    let track_w = (vp_w - SCROLLBAR_MARGIN * 2.0 - corner).max(SCROLLBAR_MIN_THUMB);
    let thumb_w =
        ((vp_w / content_width) * track_w).clamp(SCROLLBAR_MIN_THUMB.min(track_w), track_w);
    let travel = (track_w - thumb_w).max(0.0);
    let frac = (scroll_x / max_x).clamp(0.0, 1.0);
    let thumb_x = track_x + travel * frac;
    Some((
        Rect::new(track_x, track_y, track_w, SCROLLBAR_THICKNESS),
        Rect::new(thumb_x, track_y, thumb_w, SCROLLBAR_THICKNESS),
    ))
}

/// Maps a pointer coordinate along a scrollbar track to a scroll offset in `0..=max_scroll`.
pub(crate) fn pointer_to_scroll_offset(
    pointer_coord: f32,
    track_start: f32,
    track_len: f32,
    thumb_len: f32,
    max_scroll: f32,
) -> f32 {
    let travel = (track_len - thumb_len).max(1.0);
    let centered = pointer_coord - track_start - thumb_len * 0.5;
    ((centered / travel).clamp(0.0, 1.0)) * max_scroll.max(0.0)
}

/// Paints rounded vertical and/or horizontal scrollbar overlays for a scrollable container.
pub(crate) fn paint_scrollbars(
    window: &mut Window,
    theme: &Theme,
    bounds: Bounds<Pixels>,
    content_size: Size<Pixels>,
    offset: Point<Pixels>,
    scroll_x: bool,
    scroll_y: bool,
) {
    let has_v = scroll_y && (content_size.height.0 - bounds.size.height.0) > 0.5;
    let has_h = scroll_x && (content_size.width.0 - bounds.size.width.0) > 0.5;
    let mouse = window.mouse_position();
    let radius = SCROLLBAR_THICKNESS * 0.5;
    let radii = Corners::all(radius);
    let zero_edges = gedk_platform::Edges::ZERO;

    if has_v
        && let Some((track, thumb)) =
            vertical_scrollbar_rects(bounds, content_size.height.0, offset.y.0, has_h)
    {
        let hovered = mouse.x.0 >= track.x
            && mouse.x.0 <= track.x + track.width
            && mouse.y.0 >= track.y
            && mouse.y.0 <= track.y + track.height;
        window.scene_mut().insert_quad_ex(
            track,
            QuadBackground::Solid(theme.scrollbar_track.to_array()),
            [0.0; 4],
            radii,
            zero_edges,
            gedk_platform::BorderStyle::Solid,
        );
        let thumb_color = if hovered {
            theme.scrollbar_thumb_hover
        } else {
            theme.scrollbar_thumb
        };
        window.scene_mut().insert_quad_ex(
            thumb,
            QuadBackground::Solid(thumb_color.to_array()),
            [0.0; 4],
            radii,
            zero_edges,
            gedk_platform::BorderStyle::Solid,
        );
    }

    if has_h
        && let Some((track, thumb)) =
            horizontal_scrollbar_rects(bounds, content_size.width.0, offset.x.0, has_v)
    {
        let hovered = mouse.x.0 >= track.x
            && mouse.x.0 <= track.x + track.width
            && mouse.y.0 >= track.y
            && mouse.y.0 <= track.y + track.height;
        window.scene_mut().insert_quad_ex(
            track,
            QuadBackground::Solid(theme.scrollbar_track.to_array()),
            [0.0; 4],
            radii,
            zero_edges,
            gedk_platform::BorderStyle::Solid,
        );
        let thumb_color = if hovered {
            theme.scrollbar_thumb_hover
        } else {
            theme.scrollbar_thumb
        };
        window.scene_mut().insert_quad_ex(
            thumb,
            QuadBackground::Solid(thumb_color.to_array()),
            [0.0; 4],
            radii,
            zero_edges,
            gedk_platform::BorderStyle::Solid,
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app::App;
    use crate::element::IntoElement;
    use crate::elements::{div, uniform_list};
    use crate::style::Styled;
    use gedk_platform::{Modifiers, PlatformEvent, WindowId};

    #[test]
    fn scroll_handle_and_uniform_list_support_wheel_and_programmatic_scroll() {
        let mut app = App::new();
        let mut win = Window::new(WindowId::PRIMARY, Size::new(px(300.0), px(120.0)), 1.0);
        let handle = ScrollHandle::new();

        let build = |h: &ScrollHandle| {
            uniform_list("rows", 50, |range, _, _| {
                range
                    .map(|i| div().h(px(24.0)).child(format!("Row {i}")))
                    .collect::<Vec<_>>()
            })
            .item_height(px(24.0))
            .track_scroll(h)
            .size_full()
            .into_any_element()
        };

        win.draw_element(build(&handle), &mut app);
        assert!((handle.content_size().height.0 - 1200.0).abs() < 0.5);
        assert!((handle.max_offset().y.0 - 1080.0).abs() < 0.5);
        // Scrollbar track + thumb quads should be painted.
        assert!(win.scene().quads().len() >= 2);

        // Mouse wheel scrolls down (negative delta_y) on UniformList and updates ScrollHandle.
        win.handle_platform_event(
            &PlatformEvent::PointerScroll {
                window_id: WindowId::PRIMARY,
                delta_x: 0.0,
                delta_y: -3.0,
                x: 50.0,
                y: 50.0,
                modifiers: Modifiers::empty(),
            },
            &mut app,
        );
        assert!(handle.offset().y.0 > 0.0);

        // Programmatic scroll_to_item & scroll_to_top work cleanly.
        handle.scroll_to_item(40, px(24.0));
        win.draw_element(build(&handle), &mut app);
        assert!(handle.offset().y.0 >= 840.0);
        handle.scroll_to_top();
        assert!((handle.offset().y.0).abs() < 0.1);
    }

    fn pointer_button(win: &mut Window, app: &mut App, pressed: bool, x: f32, y: f32) {
        win.handle_platform_event(
            &PlatformEvent::PointerButton {
                window_id: WindowId::PRIMARY,
                button: 1,
                pressed,
                x,
                y,
                modifiers: Modifiers::empty(),
            },
            app,
        );
    }

    fn pointer_move(win: &mut Window, app: &mut App, x: f32, y: f32) {
        win.handle_platform_event(
            &PlatformEvent::PointerMoved {
                window_id: WindowId::PRIMARY,
                x,
                y,
                delta_x: 0.0,
                delta_y: 0.0,
                modifiers: Modifiers::empty(),
            },
            app,
        );
    }

    #[test]
    fn scroll_to_bottom_reaches_content_added_in_the_same_update() {
        let mut app = App::new();
        let mut win = Window::new(WindowId::PRIMARY, Size::new(px(300.0), px(120.0)), 1.0);
        let handle = ScrollHandle::new();
        let build = |rows: usize, h: &ScrollHandle| {
            let mut list = div()
                .id("rows")
                .size_full()
                .flex()
                .flex_col()
                .overflow_y_scroll()
                .track_scroll(h);
            for i in 0..rows {
                list = list.child(div().h(px(24.0)).flex_shrink_0().child(format!("Row {i}")));
            }
            list.into_any_element()
        };

        win.draw_element(build(10, &handle), &mut app);
        let short = handle.max_offset().y.0;
        assert!(short > 100.0);

        // A row is appended and the view asks for the bottom before the next layout.
        handle.scroll_to_bottom();
        win.draw_element(build(30, &handle), &mut app);
        let tall = handle.max_offset().y.0;
        assert!(tall > short + 400.0);
        assert!(
            (handle.offset().y.0 - tall).abs() < 0.5,
            "at the new bottom, not the old one ({} of {tall})",
            handle.offset().y.0
        );

        // It applies once: later content does not drag the view along.
        win.draw_element(build(50, &handle), &mut app);
        assert!((handle.offset().y.0 - tall).abs() < 0.5);

        // Scrolling away before the layout cancels it.
        handle.scroll_to_bottom();
        handle.scroll_to_top();
        win.draw_element(build(60, &handle), &mut app);
        assert_eq!(handle.offset().y.0, 0.0);
    }

    /// Presses on the vertical scrollbar thumb, drags it down across redraws, releases, and
    /// checks that the content follows the thumb only while the button is held.
    fn assert_thumb_drag_scrolls(build: impl Fn(&ScrollHandle) -> crate::element::AnyElement) {
        let mut app = App::new();
        let mut win = Window::new(WindowId::PRIMARY, Size::new(px(300.0), px(120.0)), 1.0);
        let handle = ScrollHandle::new();
        win.draw_element(build(&handle), &mut app);
        assert!(handle.max_offset().y.0 > 1000.0);

        pointer_button(&mut win, &mut app, true, 294.0, 14.0);
        let pressed = handle.offset().y.0;
        // Each offset change redraws the frame, rebuilding the element's listeners.
        win.draw_element(build(&handle), &mut app);
        pointer_move(&mut win, &mut app, 294.0, 60.0);
        let first = handle.offset().y.0;
        assert!(
            first > pressed,
            "thumb drag must scroll ({pressed} -> {first})"
        );
        win.draw_element(build(&handle), &mut app);
        pointer_move(&mut win, &mut app, 294.0, 100.0);
        let second = handle.offset().y.0;
        assert!(
            second > first,
            "drag must continue across redraws ({first} -> {second})"
        );

        pointer_button(&mut win, &mut app, false, 294.0, 100.0);
        win.draw_element(build(&handle), &mut app);
        pointer_move(&mut win, &mut app, 294.0, 20.0);
        assert_eq!(handle.offset().y.0, second, "release must end the drag");
    }

    #[test]
    fn div_scrollbar_thumb_drag_scrolls_content() {
        assert_thumb_drag_scrolls(|h| {
            div()
                .id("scroller")
                .size_full()
                .flex()
                .flex_col()
                .overflow_y_scroll()
                .track_scroll(h)
                .child(div().h(px(1200.0)).flex_shrink_0())
                .into_any_element()
        });
    }

    #[test]
    fn uniform_list_scrollbar_thumb_drag_scrolls_content() {
        assert_thumb_drag_scrolls(|h| {
            uniform_list("rows", 50, |range, _, _| {
                range.map(|_| div().h(px(24.0))).collect::<Vec<_>>()
            })
            .item_height(px(24.0))
            .size_full()
            .track_scroll(h)
            .into_any_element()
        });
    }

    #[test]
    fn programmatic_scroll_handle_changes_request_a_redraw() {
        use crate::element::Render;

        struct ListView {
            handle: ScrollHandle,
        }
        impl Render for ListView {
            fn render(
                &mut self,
                _window: &mut Window,
                _cx: &mut crate::app::Context<Self>,
            ) -> impl IntoElement {
                uniform_list("rows", 100, |range, _, _| {
                    range
                        .map(|i| div().h(px(24.0)).child(format!("row {i}")))
                        .collect::<Vec<_>>()
                })
                .item_height(px(24.0))
                .size_full()
                .track_scroll(&self.handle)
            }
        }

        let mut app = App::new();
        let handle = ScrollHandle::new();
        let view = app.new_entity(|_| ListView {
            handle: handle.clone(),
        });
        let mut win = Window::new(WindowId::PRIMARY, Size::new(px(300.0), px(120.0)), 1.0);
        win.draw(&view, &mut app);
        // Let the frame settle so only the handle change below can request a redraw.
        while win.draw_if_needed(&view, &mut app) {}
        let has_row = |win: &Window, name: &str| {
            win.accessibility_specs()
                .iter()
                .any(|n| n.name.as_deref() == Some(name))
        };
        assert!(has_row(&win, "row 0"));

        handle.scroll_to_bottom();
        assert!(win.needs_redraw_for(&view, &app));
        assert!(win.draw_if_needed(&view, &mut app));
        assert!(!has_row(&win, "row 0"));
        assert!(has_row(&win, "row 99"));

        // Re-applying the rendered offset is not a change and must not force a redraw.
        while win.draw_if_needed(&view, &mut app) {}
        handle.scroll_to_bottom();
        assert!(!win.needs_redraw_for(&view, &app));
    }

    #[test]
    fn nearest_scroll_delta_matches_block_nearest_semantics() {
        // Fully contained -> no scroll.
        assert_eq!(nearest_scroll_delta(20.0, 60.0, 0.0, 100.0), 0.0);
        // Spans entire viewport -> no scroll.
        assert_eq!(nearest_scroll_delta(-20.0, 140.0, 0.0, 100.0), 0.0);
        // Partially below -> minimal scroll down to align bottom.
        assert_eq!(nearest_scroll_delta(80.0, 120.0, 0.0, 100.0), 20.0);
        // Partially above -> minimal scroll up to align top.
        assert_eq!(nearest_scroll_delta(-15.0, 25.0, 0.0, 100.0), -15.0);
        // Completely below -> align bottom edge.
        assert_eq!(nearest_scroll_delta(200.0, 240.0, 0.0, 100.0), 140.0);
        // Completely above -> align top edge.
        assert_eq!(nearest_scroll_delta(-90.0, -50.0, 0.0, 100.0), -90.0);
        // Taller than viewport below -> minimal shift aligns top edge.
        assert_eq!(nearest_scroll_delta(120.0, 320.0, 0.0, 100.0), 120.0);
        // Taller than viewport above -> minimal shift aligns bottom edge.
        assert_eq!(nearest_scroll_delta(-260.0, -60.0, 0.0, 100.0), -160.0);
    }

    #[test]
    fn focus_movement_reveals_descendants_across_nested_horizontal_and_uniform_list_scrollers() {
        use crate::element::Render;
        use crate::elements::button;
        use crate::focus::FocusHandle;
        use crate::testing::TestApp;

        struct NestedScrollView {
            outer: ScrollHandle,
            inner: ScrollHandle,
            horiz: ScrollHandle,
            list: ScrollHandle,
            deep_target: FocusHandle,
            far_right: FocusHandle,
            show_deferred_target: bool,
            deferred_target: FocusHandle,
        }

        impl Render for NestedScrollView {
            fn render(
                &mut self,
                _window: &mut Window,
                _cx: &mut crate::app::Context<Self>,
            ) -> impl IntoElement {
                let mut inner_col = div()
                    .id("inner-scroll")
                    .h(px(120.0))
                    .w(px(260.0))
                    .flex()
                    .flex_col()
                    .flex_shrink_0()
                    .overflow_y_scroll()
                    .track_scroll(&self.inner);
                for i in 0..8usize {
                    let mut btn = button(("inner-btn", i), format!("Inner {i}"));
                    if i == 7 {
                        btn = btn.track_focus(&self.deep_target);
                    }
                    inner_col = inner_col.child(div().h(px(40.0)).flex_shrink_0().child(btn));
                }
                if self.show_deferred_target {
                    inner_col = inner_col.child(div().h(px(40.0)).flex_shrink_0().child(
                        button("late-btn", "Late target").track_focus(&self.deferred_target),
                    ));
                }

                let mut horiz_row = div()
                    .id("horiz-scroll")
                    .w(px(200.0))
                    .h(px(44.0))
                    .flex()
                    .flex_row()
                    .flex_shrink_0()
                    .overflow_x_scroll()
                    .track_scroll(&self.horiz);
                for i in 0..6usize {
                    let mut btn = button(("h-btn", i), format!("Col {i}"));
                    if i == 5 {
                        btn = btn.track_focus(&self.far_right);
                    }
                    horiz_row = horiz_row.child(div().w(px(100.0)).flex_shrink_0().child(btn));
                }

                let list_el = uniform_list("ulist", 10, |range, _, _| {
                    range
                        .map(|i| {
                            div()
                                .h(px(40.0))
                                .child(button(("ul-row", i), format!("UL {i}")))
                        })
                        .collect::<Vec<_>>()
                })
                .item_height(px(40.0))
                .h(px(100.0))
                .w(px(240.0))
                .flex_shrink_0()
                .track_scroll(&self.list);

                div()
                    .size_full()
                    .flex()
                    .flex_col()
                    .child(
                        div()
                            .id("outer-scroll")
                            .h(px(160.0))
                            .w(px(300.0))
                            .flex()
                            .flex_col()
                            .flex_shrink_0()
                            .overflow_y_scroll()
                            .track_scroll(&self.outer)
                            .child(
                                div()
                                    .h(px(50.0))
                                    .flex_shrink_0()
                                    .child(button("top-btn", "Top")),
                            )
                            .child(div().h(px(180.0)).flex_shrink_0())
                            .child(inner_col)
                            .child(horiz_row),
                    )
                    .child(list_el)
            }
        }

        let mut harness = TestApp::open_window(400.0, 320.0, |app| {
            app.new_entity(|cx| NestedScrollView {
                outer: ScrollHandle::new(),
                inner: ScrollHandle::new(),
                horiz: ScrollHandle::new(),
                list: ScrollHandle::new(),
                deep_target: cx.focus_handle(),
                far_right: cx.focus_handle(),
                show_deferred_target: false,
                deferred_target: cx.focus_handle(),
            })
        });

        let outer = harness.read_root().outer.clone();
        let inner = harness.read_root().inner.clone();
        let horiz = harness.read_root().horiz.clone();
        let list = harness.read_root().list.clone();
        let deep_target = harness.read_root().deep_target.clone();
        let far_right = harness.read_root().far_right.clone();
        let deferred_target = harness.read_root().deferred_target.clone();

        // Pointer click on an already-visible button must not scroll the container.
        assert!(harness.click_by_name("Top"));
        assert_eq!(outer.offset().y.0, 0.0);

        // Programmatic focus on a deeply nested offscreen button reveals it in BOTH inner and
        // outer scrolling ancestors in one draw.
        {
            let mut app = std::mem::take(harness.app_mut());
            harness.window_mut().focus(&deep_target, &mut app);
            *harness.app_mut() = app;
        }
        harness.draw();
        let inner7 = harness.focused_node().expect("Inner 7 focused");
        assert_eq!(inner7.name.as_deref(), Some("Inner 7"));
        assert!(
            inner.offset().y.0 > 0.0 && outer.offset().y.0 > 0.0,
            "both inner ({:?}) and outer ({:?}) scrollers must advance",
            inner.offset(),
            outer.offset()
        );
        assert!(
            inner7.bounds.origin.y.0 >= 0.0
                && inner7.bounds.origin.y.0 + inner7.bounds.size.height.0 <= 160.5,
            "Inner 7 ({:?}) must be visible within the outer 160px viewport",
            inner7.bounds
        );

        // Programmatic focus on a horizontally clipped button inside a vertical outer scroller
        // scrolls X on the horizontal scroller and Y on the outer scroller.
        {
            let mut app = std::mem::take(harness.app_mut());
            harness.window_mut().focus(&far_right, &mut app);
            *harness.app_mut() = app;
        }
        harness.draw();
        let col5 = harness.focused_node().expect("Col 5 focused");
        assert_eq!(col5.name.as_deref(), Some("Col 5"));
        assert!(
            horiz.offset().x.0 > 0.0,
            "horizontal scroller must reveal Col 5 ({:?})",
            horiz.offset()
        );
        assert!(
            col5.bounds.origin.x.0 >= 0.0
                && col5.bounds.origin.x.0 + col5.bounds.size.width.0 <= 200.5,
            "Col 5 ({:?}) must be inside the 200px horizontal viewport",
            col5.bounds
        );

        // Programmatic focus called BEFORE the target is mounted queues a pending reveal that
        // completes once the element prepaints.
        harness.update_root(|this, cx| {
            this.show_deferred_target = true;
            cx.notify();
        });
        // Reset scroll to top, hide again, then focus and show in the same tick before draw.
        inner.scroll_to_top();
        outer.scroll_to_top();
        harness.update_root(|this, cx| {
            this.show_deferred_target = false;
            cx.notify();
        });
        {
            let mut app = std::mem::take(harness.app_mut());
            harness.window_mut().focus(&deferred_target, &mut app);
            *harness.app_mut() = app;
        }
        harness.update_root(|this, cx| {
            this.show_deferred_target = true;
            cx.notify();
        });
        // Second draw renders with the scroll offset applied by pending focus reveal.
        harness.draw();
        let late = harness.focused_node().expect("Late target focused");
        assert_eq!(late.name.as_deref(), Some("Late target"));
        assert!(
            late.bounds.origin.y.0 >= 0.0
                && late.bounds.origin.y.0 + late.bounds.size.height.0 <= 160.5,
            "newly mounted focused target ({:?}) must scroll into view",
            late.bounds
        );

        // UniformList: click UL 0 (visible, no scroll), then Tab to UL 2 (partially clipped at
        // y=80..120 inside the 100px list viewport) -> scrolls minimally by 20px so UL 2 fits.
        assert!(harness.click_by_name("UL 0"));
        assert_eq!(list.offset().y.0, 0.0);
        harness.press_key("tab", Modifiers::empty()); // UL 1 (y=40..80, visible)
        assert_eq!(list.offset().y.0, 0.0);
        harness.press_key("tab", Modifiers::empty()); // UL 2 (y=80..120 -> scrolls 20px)
        assert!(
            (list.offset().y.0 - 20.0).abs() < 0.5,
            "UniformList should scroll minimally by 20px to reveal UL 2, got {:?}",
            list.offset()
        );
        let ul2 = harness.focused_node().expect("UL 2 focused");
        assert_eq!(ul2.name.as_deref(), Some("UL 2"));
        assert!(
            ul2.bounds.origin.y.0 >= 160.0 - 0.5
                && ul2.bounds.origin.y.0 + ul2.bounds.size.height.0 <= 260.5,
            "UL 2 ({:?}) must lie inside UniformList viewport [160, 260]",
            ul2.bounds
        );
    }

    #[test]
    fn pointer_focus_uses_nearest_and_handleless_scroller_reveals_on_tab() {
        use crate::element::Render;
        use crate::elements::{MenuItem, button, menu_button};
        use crate::testing::TestApp;

        struct HandlelessView {
            tracked: ScrollHandle,
        }

        impl Render for HandlelessView {
            fn render(
                &mut self,
                _window: &mut Window,
                _cx: &mut crate::app::Context<Self>,
            ) -> impl IntoElement {
                let mut plain_scroller = div()
                    .id("plain-scroll")
                    .h(px(100.0))
                    .w(px(200.0))
                    .flex()
                    .flex_col()
                    .flex_shrink_0()
                    .overflow_y_scroll();
                for i in 0..6usize {
                    plain_scroller = plain_scroller.child(
                        div()
                            .h(px(40.0))
                            .flex_shrink_0()
                            .child(button(("plain", i), format!("Plain {i}"))),
                    );
                }

                let mut tracked_scroller = div()
                    .id("tracked-scroll")
                    .h(px(100.0))
                    .w(px(200.0))
                    .flex()
                    .flex_col()
                    .flex_shrink_0()
                    .overflow_y_scroll()
                    .track_scroll(&self.tracked);
                for i in 0..6usize {
                    tracked_scroller = tracked_scroller.child(
                        div()
                            .h(px(40.0))
                            .flex_shrink_0()
                            .child(button(("trk", i), format!("Trk {i}"))),
                    );
                }
                tracked_scroller = tracked_scroller.child(div().h(px(40.0)).flex_shrink_0().child(
                    menu_button("mbtn", "Menu").item(MenuItem::action("Item 1", |_, _| {})),
                ));

                div()
                    .size_full()
                    .flex()
                    .flex_row()
                    .child(plain_scroller)
                    .child(tracked_scroller)
            }
        }

        let mut harness = TestApp::open_window(440.0, 200.0, |app| {
            app.new_entity(|_| HandlelessView {
                tracked: ScrollHandle::new(),
            })
        });
        let tracked = harness.read_root().tracked.clone();

        // Tab through a handleless overflow_y_scroll Div to Plain 5: must scroll into [0, 100].
        for _ in 0..6 {
            harness.press_key("tab", Modifiers::empty());
        }
        let plain5 = harness.focused_node().expect("Plain 5 focused");
        assert_eq!(plain5.name.as_deref(), Some("Plain 5"));
        assert!(
            plain5.bounds.origin.y.0 >= -0.5
                && plain5.bounds.origin.y.0 + plain5.bounds.size.height.0 <= 100.5,
            "Plain 5 ({:?}) must scroll into view inside handleless scroller [0, 100]",
            plain5.bounds
        );

        // Clicking a fully visible button (Trk 1 at y=40..80) must NOT scroll at all.
        assert!(harness.click_by_name("Trk 1"));
        assert_eq!(tracked.offset().y.0, 0.0);

        // Clicking the visible top half of partially-clipped Trk 2 (y=80..120 in [0, 100])
        // scrolls minimally by 20px ("nearest"), NOT jumping Trk 2 to y=0.
        let trk2_before = harness.find_by_name("Trk 2").unwrap().bounds;
        assert!((trk2_before.origin.y.0 - 80.0).abs() < 0.5);
        harness.click_at(trk2_before.origin.x.0 + 10.0, 90.0);
        assert!(
            (tracked.offset().y.0 - 20.0).abs() < 0.5,
            "clicking partially clipped Trk 2 should scroll minimally by 20px, got {:?}",
            tracked.offset()
        );

        // Opening a Menu inside a scrolled Div moves focus to the deferred menu panel without
        // disturbing the enclosing Div's scroll offset.
        tracked.scroll_to_bottom();
        harness.draw();
        let before_menu = tracked.offset().y.0;
        assert!(harness.click_by_name("Menu"));
        assert!(
            (tracked.offset().y.0 - before_menu).abs() < 0.5,
            "opening deferred menu must not scroll enclosing Div ({before_menu} -> {:?})",
            tracked.offset()
        );
    }
}
