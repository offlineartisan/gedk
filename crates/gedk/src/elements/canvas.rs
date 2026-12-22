//! Custom-paint [`Canvas`] element for immediate-mode GPU primitive rendering inside the
//! 3-phase layout/prepaint/paint pipeline (waveforms, rotary knobs, meters, rulers, piano roll).

use crate::app::App;
use crate::element::{Element, ElementId, GlobalElementId};
use crate::geometry::{Bounds, Pixels};
use crate::layout::LayoutId;
use crate::style::{Overflow, Style, StyleRefinement, Styled};
use crate::window::Window;

pub type CanvasPaintFn = Box<dyn FnMut(Bounds<Pixels>, &mut Window, &mut App)>;

/// Constructs a new custom-paint [`Canvas`] element.
pub fn canvas(paint: impl FnMut(Bounds<Pixels>, &mut Window, &mut App) + 'static) -> Canvas {
    Canvas::new(paint)
}

/// Constructs a two-phase custom-paint [`CanvasWithPrepaint`] element matching the
/// `canvas(prepaint, paint)` signature (runs `prepaint` with laid-out bounds during the prepaint
/// phase and passes its return value into `paint`).
pub fn canvas_with_prepaint<T: 'static>(
    prepaint: impl FnOnce(Bounds<Pixels>, &mut Window, &mut App) -> T + 'static,
    paint: impl FnOnce(Bounds<Pixels>, T, &mut Window, &mut App) + 'static,
) -> CanvasWithPrepaint<T> {
    CanvasWithPrepaint::new(prepaint, paint)
}

type PrepaintFn<T> = Box<dyn FnOnce(Bounds<Pixels>, &mut Window, &mut App) -> T>;
type TwoPhasePaintFn<T> = Box<dyn FnOnce(Bounds<Pixels>, T, &mut Window, &mut App)>;

/// Two-phase custom-paint leaf element executing `prepaint` during layout prepaint (for recording
/// resolved bounds / hit-test geometry) and `paint` during scene emission.
pub struct CanvasWithPrepaint<T: 'static> {
    style: StyleRefinement,
    prepaint: Option<PrepaintFn<T>>,
    paint: Option<TwoPhasePaintFn<T>>,
}

impl<T: 'static> CanvasWithPrepaint<T> {
    pub fn new(
        prepaint: impl FnOnce(Bounds<Pixels>, &mut Window, &mut App) -> T + 'static,
        paint: impl FnOnce(Bounds<Pixels>, T, &mut Window, &mut App) + 'static,
    ) -> Self {
        Self {
            style: StyleRefinement::default(),
            prepaint: Some(Box::new(prepaint)),
            paint: Some(Box::new(paint)),
        }
    }
}

impl<T: 'static> Styled for CanvasWithPrepaint<T> {
    fn style(&mut self) -> &mut StyleRefinement {
        &mut self.style
    }
}

impl<T: 'static> Element for CanvasWithPrepaint<T> {
    type RequestLayoutState = CanvasLayoutState;
    type PrepaintState = Option<T>;

    fn id(&self) -> Option<ElementId> {
        None
    }

    fn request_layout(
        &mut self,
        _id: Option<&GlobalElementId>,
        window: &mut Window,
        _cx: &mut App,
    ) -> (LayoutId, Self::RequestLayoutState) {
        let style = Style::from_refinement(&self.style);
        let layout_id = window.request_layout(&style, &[]);
        (layout_id, CanvasLayoutState { style })
    }

    fn prepaint(
        &mut self,
        _id: Option<&GlobalElementId>,
        bounds: Bounds<Pixels>,
        _req: &mut Self::RequestLayoutState,
        window: &mut Window,
        cx: &mut App,
    ) -> Self::PrepaintState {
        self.prepaint.take().map(|f| f(bounds, window, cx))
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
        let opacity = req.style.opacity;
        if opacity <= 0.001 || bounds.is_empty() {
            return;
        }

        let has_bg = req.style.background.is_some_and(|c| c.a > 0.0);
        let bw = req.style.border_widths;
        let has_border = req.style.border_color.is_some_and(|c| c.a > 0.0)
            && (bw.top.0 > 0.0 || bw.right.0 > 0.0 || bw.bottom.0 > 0.0 || bw.left.0 > 0.0);
        if has_bg || has_border {
            let bg = req
                .style
                .background
                .map(|c| c.opacity(opacity).to_array())
                .unwrap_or([0.0, 0.0, 0.0, 0.0]);
            let bc = req
                .style
                .border_color
                .map(|c| c.opacity(opacity).to_array())
                .unwrap_or([0.0, 0.0, 0.0, 0.0]);
            window.scene_mut().insert_quad(
                bounds.to_rect(),
                bg,
                bc,
                req.style.corner_radii.to_scene(),
                bw.to_scene(),
            );
        }

        if let (Some(paint_fn), Some(state)) = (self.paint.take(), prepaint.take()) {
            let clip_x = req.style.overflow.x != Overflow::Visible;
            let clip_y = req.style.overflow.y != Overflow::Visible;
            window.with_axis_content_mask(bounds, clip_x, clip_y, |win| {
                paint_fn(bounds, state, win, cx);
            });
        }
    }
}

/// Styled custom-paint leaf element that invokes a user callback with its resolved [`Bounds`]
/// during the paint phase so arbitrary batched [`gedk_platform::Scene`] primitives and shaped
/// text runs can be emitted without per-primitive layout nodes.
pub struct Canvas {
    style: StyleRefinement,
    paint: CanvasPaintFn,
}

impl Canvas {
    pub fn new(paint: impl FnMut(Bounds<Pixels>, &mut Window, &mut App) + 'static) -> Self {
        Self {
            style: StyleRefinement::default(),
            paint: Box::new(paint),
        }
    }
}

impl Styled for Canvas {
    fn style(&mut self) -> &mut StyleRefinement {
        &mut self.style
    }
}

pub struct CanvasLayoutState {
    style: Style,
}

impl Element for Canvas {
    type RequestLayoutState = CanvasLayoutState;
    type PrepaintState = ();

    fn id(&self) -> Option<ElementId> {
        None
    }

    fn request_layout(
        &mut self,
        _id: Option<&GlobalElementId>,
        window: &mut Window,
        _cx: &mut App,
    ) -> (LayoutId, Self::RequestLayoutState) {
        let style = Style::from_refinement(&self.style);
        let layout_id = window.request_layout(&style, &[]);
        (layout_id, CanvasLayoutState { style })
    }

    fn prepaint(
        &mut self,
        _id: Option<&GlobalElementId>,
        _bounds: Bounds<Pixels>,
        _req: &mut Self::RequestLayoutState,
        _window: &mut Window,
        _cx: &mut App,
    ) {
    }

    fn paint(
        &mut self,
        _id: Option<&GlobalElementId>,
        bounds: Bounds<Pixels>,
        req: &mut Self::RequestLayoutState,
        _prepaint: &mut Self::PrepaintState,
        window: &mut Window,
        cx: &mut App,
    ) {
        let opacity = req.style.opacity;
        if opacity <= 0.001 || bounds.is_empty() {
            return;
        }

        let has_bg = req.style.background.is_some_and(|c| c.a > 0.0);
        let bw = req.style.border_widths;
        let has_border = req.style.border_color.is_some_and(|c| c.a > 0.0)
            && (bw.top.0 > 0.0 || bw.right.0 > 0.0 || bw.bottom.0 > 0.0 || bw.left.0 > 0.0);
        if has_bg || has_border {
            let bg = req
                .style
                .background
                .map(|c| c.opacity(opacity).to_array())
                .unwrap_or([0.0, 0.0, 0.0, 0.0]);
            let bc = req
                .style
                .border_color
                .map(|c| c.opacity(opacity).to_array())
                .unwrap_or([0.0, 0.0, 0.0, 0.0]);
            window.scene_mut().insert_quad(
                bounds.to_rect(),
                bg,
                bc,
                req.style.corner_radii.to_scene(),
                bw.to_scene(),
            );
        }

        let clip_x = req.style.overflow.x != Overflow::Visible;
        let clip_y = req.style.overflow.y != Overflow::Visible;
        let paint_fn = &mut self.paint;
        window.with_axis_content_mask(bounds, clip_x, clip_y, |win| paint_fn(bounds, win, cx));
    }
}
