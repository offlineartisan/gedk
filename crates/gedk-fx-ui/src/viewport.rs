//! 2D pannable and zoomable canvas container with world ↔ screen coordinate transforms
//! (`MIT OR Apache-2.0`).

use gedk::prelude::*;
use serde::{Deserialize, Serialize};

/// Pure coordinate-space transform for an infinite 2D workspace canvas.
///
/// Mapping:
/// `screen = world * zoom + pan`
/// `world  = (screen - pan) / zoom`
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct CanvasTransform {
    /// Horizontal pan offset in logical screen pixels.
    pub pan_x: f32,
    /// Vertical pan offset in logical screen pixels.
    pub pan_y: f32,
    /// Uniform zoom scale factor (`min_zoom ..= max_zoom`).
    pub zoom: f32,
    pub min_zoom: f32,
    pub max_zoom: f32,
}

impl Default for CanvasTransform {
    fn default() -> Self {
        Self {
            pan_x: 0.0,
            pan_y: 0.0,
            zoom: 1.0,
            min_zoom: 0.25,
            max_zoom: 4.0,
        }
    }
}

impl CanvasTransform {
    pub fn new(pan_x: f32, pan_y: f32, zoom: f32) -> Self {
        let mut t = Self::default();
        t.pan_x = pan_x;
        t.pan_y = pan_y;
        t.zoom = zoom.clamp(t.min_zoom, t.max_zoom);
        t
    }

    #[inline]
    pub fn world_to_screen(&self, world: Point<Pixels>) -> Point<Pixels> {
        point(
            px(world.x.0 * self.zoom + self.pan_x),
            px(world.y.0 * self.zoom + self.pan_y),
        )
    }

    #[inline]
    pub fn screen_to_world(&self, screen: Point<Pixels>) -> Point<Pixels> {
        let inv = 1.0 / self.zoom.max(1e-4);
        point(
            px((screen.x.0 - self.pan_x) * inv),
            px((screen.y.0 - self.pan_y) * inv),
        )
    }

    #[inline]
    pub fn world_size_to_screen(&self, s: Size<Pixels>) -> Size<Pixels> {
        size(px(s.width.0 * self.zoom), px(s.height.0 * self.zoom))
    }

    #[inline]
    pub fn world_rect_to_screen(&self, rect: Bounds<Pixels>) -> Bounds<Pixels> {
        Bounds::new(
            self.world_to_screen(rect.origin),
            self.world_size_to_screen(rect.size),
        )
    }

    #[inline]
    pub fn screen_rect_to_world(&self, rect: Bounds<Pixels>) -> Bounds<Pixels> {
        let inv = 1.0 / self.zoom.max(1e-4);
        Bounds::new(
            self.screen_to_world(rect.origin),
            size(px(rect.size.width.0 * inv), px(rect.size.height.0 * inv)),
        )
    }

    /// Translates the viewport by `delta` screen pixels.
    pub fn pan_by(&mut self, dx: f32, dy: f32) {
        self.pan_x += dx;
        self.pan_y += dy;
    }

    /// Zooms by `factor` while keeping `screen_anchor` stationary in world coordinates.
    pub fn zoom_at(&mut self, screen_anchor: Point<Pixels>, factor: f32) {
        let world_before = self.screen_to_world(screen_anchor);
        let new_zoom = (self.zoom * factor).clamp(self.min_zoom, self.max_zoom);
        self.zoom = new_zoom;
        self.pan_x = screen_anchor.x.0 - world_before.x.0 * new_zoom;
        self.pan_y = screen_anchor.y.0 - world_before.y.0 * new_zoom;
    }

    /// Centers and fits `world_bounds` inside a `viewport_size` with optional pixel `margin`.
    pub fn fit_bounds(
        &mut self,
        world_bounds: Bounds<Pixels>,
        viewport_size: Size<Pixels>,
        margin: f32,
    ) {
        let avail_w = (viewport_size.width.0 - 2.0 * margin).max(1.0);
        let avail_h = (viewport_size.height.0 - 2.0 * margin).max(1.0);
        let bw = world_bounds.size.width.0.max(1.0);
        let bh = world_bounds.size.height.0.max(1.0);
        let zoom = (avail_w / bw).min(avail_h / bh).clamp(self.min_zoom, self.max_zoom);
        self.zoom = zoom;
        let cx = world_bounds.origin.x.0 + bw * 0.5;
        let cy = world_bounds.origin.y.0 + bh * 0.5;
        self.pan_x = viewport_size.width.0 * 0.5 - cx * zoom;
        self.pan_y = viewport_size.height.0 * 0.5 - cy * zoom;
    }
}

/// Interactive state for a 2D pannable/zoomable canvas container.
#[derive(Debug, Clone, Default)]
pub struct Viewport2D {
    pub transform: CanvasTransform,
    pub panning: bool,
    pub last_pointer: Point<Pixels>,
    pub grid_spacing: f32,
}

impl Viewport2D {
    pub fn new() -> Self {
        Self {
            transform: CanvasTransform::default(),
            panning: false,
            last_pointer: Point::ZERO,
            grid_spacing: 15.0,
        }
    }

    pub fn begin_pan(&mut self, pos: Point<Pixels>) {
        self.panning = true;
        self.last_pointer = pos;
    }

    pub fn update_pan(&mut self, pos: Point<Pixels>) -> bool {
        if !self.panning {
            return false;
        }
        let dx = pos.x.0 - self.last_pointer.x.0;
        let dy = pos.y.0 - self.last_pointer.y.0;
        self.last_pointer = pos;
        self.transform.pan_by(dx, dy);
        true
    }

    pub fn end_pan(&mut self) {
        self.panning = false;
    }

    /// Handles scroll-wheel pan or Ctrl+scroll zoom anchored at `cursor`.
    pub fn handle_wheel(&mut self, cursor: Point<Pixels>, delta_x: f32, delta_y: f32, zoom_mod: bool) {
        if zoom_mod {
            let factor = (1.0 + delta_y * 0.0025).clamp(0.5, 2.0);
            self.transform.zoom_at(cursor, factor);
        } else {
            self.transform.pan_by(delta_x, delta_y);
        }
    }

    /// Paints a subtle world-space background dot/line grid into `window`'s scene.
    pub fn paint_background_grid(&self, bounds: Bounds<Pixels>, window: &mut Window, grid_color: Rgba) {
        let step = (self.grid_spacing * self.transform.zoom).max(4.0);
        if step < 6.0 {
            return;
        }
        let mut pb = PathBuilder::stroke(px(1.0));
        let start_x = bounds.origin.x.0 + ((self.transform.pan_x % step) + step) % step;
        let end_x = bounds.origin.x.0 + bounds.size.width.0;
        let mut x = start_x;
        while x <= end_x {
            pb.move_to(point(px(x), bounds.origin.y));
            pb.line_to(point(px(x), px(bounds.origin.y.0 + bounds.size.height.0)));
            x += step;
        }
        let start_y = bounds.origin.y.0 + ((self.transform.pan_y % step) + step) % step;
        let end_y = bounds.origin.y.0 + bounds.size.height.0;
        let mut y = start_y;
        while y <= end_y {
            pb.move_to(point(bounds.origin.x, px(y)));
            pb.line_to(point(px(bounds.origin.x.0 + bounds.size.width.0), px(y)));
            y += step;
        }
        window.paint_path_builder(&mut pb, grid_color);
    }
}

/// Builds a 2D pannable/zoomable `gedk` container wrapping an inner paint callback
/// and child elements.
pub fn viewport_container(
    id: impl Into<ElementId>,
    bg_color: Rgba,
    viewport: Viewport2D,
    grid_color: Rgba,
) -> Div {
    let vp_for_grid = viewport;
    div()
        .id(id)
        .relative()
        .size_full()
        .overflow_hidden()
        .bg(bg_color)
        .a11y_role(AccessibilityRole::Panel)
        .a11y_name("2D Canvas Viewport")
        .child(
            canvas(move |bounds, window, _cx| {
                vp_for_grid.paint_background_grid(bounds, window, grid_color);
            })
            .absolute()
            .inset_0()
            .size_full(),
        )
}
