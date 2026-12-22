//! GPU vector path builder and tessellator (`PathBuilder`, `Path`, `PathStyle`, `StrokeOptions`,
//! `FillOptions`) producing analytically anti-aliased triangle lists for
//! [`gedk_platform::Scene::insert_path_triangles`].
//!
//! Supports:
//! - Straight lines, polygons, quadratic Béziers (`curve_to`), cubic Béziers (`cubic_bezier_to`),
//!   elliptical SVG arcs (`arc_to`), circular arcs (`arc`), circles, rounded rectangles, dash
//!   arrays, and 2D affine transforms.
//! - Continuous mitered/beveled/round-joined stroke ribbons carrying signed perpendicular distance
//!   and half-width metadata (`PathVertex::aa_stroke`) plus analytical circular SDF caps/joins
//!   (`PathVertex::aa_disc`) so thin hairline arcs (`0.5px`–`2px`) render smoothly without
//!   stair-stepping or dropout.
//! - Ear-clipped polygon fills with EvenOdd and NonZero hole bridging. The interior is inset by
//!   [`FILL_AA_FEATHER`] and a fringe carrying signed edge distance (`PathVertex::aa_edge`) spans
//!   the true edge, so the shader box-filters coverage over one physical pixel centred on it.

use gedk_platform::PathVertex;

use crate::geometry::{Bounds, Pixels, Point};

/// Perpendicular AA padding (in logical pixels) around stroke geometry so the fragment shader
/// can evaluate smooth 1-pixel analytical edge anti-aliasing.
const STROKE_AA_PAD: f32 = 0.75;
/// Half-width (in logical pixels) of the AA fringe straddling each filled contour edge.
const FILL_AA_FEATHER: f32 = 0.65;
/// Maximum flatness error (in logical pixels) when subdividing curves and arcs.
const CURVE_TOLERANCE: f32 = 0.05;

/// Stroke end-cap geometry for open subpaths.
#[derive(Debug, Copy, Clone, PartialEq, Eq, Default)]
pub enum LineCap {
    #[default]
    Butt,
    Round,
    Square,
}

/// Stroke corner-join geometry between consecutive segments.
#[derive(Debug, Copy, Clone, PartialEq, Eq, Default)]
pub enum LineJoin {
    #[default]
    Miter,
    Round,
    Bevel,
}

/// Winding rule for filled polygons.
#[derive(Debug, Copy, Clone, PartialEq, Eq, Default)]
pub enum FillRule {
    #[default]
    NonZero,
    EvenOdd,
}

/// Parameters controlling path stroke tessellation.
#[derive(Debug, Copy, Clone, PartialEq)]
pub struct StrokeOptions {
    pub line_width: f32,
    pub line_cap: LineCap,
    pub line_join: LineJoin,
    pub miter_limit: f32,
}

impl Default for StrokeOptions {
    fn default() -> Self {
        Self {
            line_width: 1.0,
            line_cap: LineCap::Butt,
            line_join: LineJoin::Miter,
            miter_limit: 4.0,
        }
    }
}

/// Parameters controlling path fill tessellation.
#[derive(Debug, Copy, Clone, PartialEq, Default)]
pub struct FillOptions {
    pub fill_rule: FillRule,
}

/// Whether a [`PathBuilder`] tessellates as a filled polygon or a stroked polyline.
#[derive(Debug, Copy, Clone, PartialEq)]
pub enum PathStyle {
    Fill(FillOptions),
    Stroke(StrokeOptions),
}

impl Default for PathStyle {
    fn default() -> Self {
        Self::Fill(FillOptions::default())
    }
}

/// 2D affine transform applied to path coordinates during [`PathBuilder::build`].
#[derive(Debug, Copy, Clone, PartialEq)]
pub struct PathTransform {
    pub m11: f32,
    pub m12: f32,
    pub m21: f32,
    pub m22: f32,
    pub tx: f32,
    pub ty: f32,
}

impl PathTransform {
    pub const IDENTITY: Self = Self {
        m11: 1.0,
        m12: 0.0,
        m21: 0.0,
        m22: 1.0,
        tx: 0.0,
        ty: 0.0,
    };

    pub const fn translation(tx: f32, ty: f32) -> Self {
        Self {
            tx,
            ty,
            ..Self::IDENTITY
        }
    }

    pub const fn scale(sx: f32, sy: f32) -> Self {
        Self {
            m11: sx,
            m12: 0.0,
            m21: 0.0,
            m22: sy,
            tx: 0.0,
            ty: 0.0,
        }
    }

    pub fn rotation(radians: f32) -> Self {
        let (s, c) = radians.sin_cos();
        Self {
            m11: c,
            m12: -s,
            m21: s,
            m22: c,
            tx: 0.0,
            ty: 0.0,
        }
    }

    #[inline]
    pub fn apply(self, p: [f32; 2]) -> [f32; 2] {
        [
            self.m11 * p[0] + self.m12 * p[1] + self.tx,
            self.m21 * p[0] + self.m22 * p[1] + self.ty,
        ]
    }
}

impl Default for PathTransform {
    fn default() -> Self {
        Self::IDENTITY
    }
}

/// Tessellated solid-color vector path ready to submit to [`crate::Window::paint_path`].
#[derive(Debug, Clone, Default)]
pub struct Path {
    pub(crate) vertices: Vec<PathVertex>,
}

impl Path {
    /// Returns the tessellated triangle-list vertices in logical window coordinates.
    pub fn vertices(&self) -> &[PathVertex] {
        &self.vertices
    }

    pub fn is_empty(&self) -> bool {
        self.vertices.is_empty()
    }
}

#[derive(Debug, Clone)]
struct Subpath {
    points: Vec<[f32; 2]>,
    closed: bool,
}

/// vector path builder supporting filled polygons, Bézier curves, elliptical &
/// circular arcs, dashed strokes, and analytically anti-aliased strokes.
#[derive(Debug, Clone)]
pub struct PathBuilder {
    style: PathStyle,
    subpaths: Vec<Subpath>,
    current: Option<Subpath>,
    dash_array: Option<Vec<f32>>,
    transform: Option<PathTransform>,
}

impl PathBuilder {
    /// Begins building a filled vector path.
    pub fn fill() -> Self {
        Self {
            style: PathStyle::Fill(FillOptions::default()),
            subpaths: Vec::new(),
            current: None,
            dash_array: None,
            transform: None,
        }
    }

    /// Begins building a stroked vector path with logical pixel `width`.
    pub fn stroke(width: Pixels) -> Self {
        Self {
            style: PathStyle::Stroke(StrokeOptions {
                line_width: width.0.max(0.0),
                ..Default::default()
            }),
            subpaths: Vec::new(),
            current: None,
            dash_array: None,
            transform: None,
        }
    }

    /// Overrides the fill/stroke style on this builder.
    pub fn with_style(mut self, style: PathStyle) -> Self {
        self.style = style;
        self
    }

    /// Sets a stroke dash pattern (alternating dash/gap lengths in logical pixels). Fills ignore it.
    pub fn dash_array(mut self, dashes: &[Pixels]) -> Self {
        if !dashes.is_empty() {
            let mut vals: Vec<f32> = dashes.iter().map(|d| d.0.max(0.0)).collect();
            if vals.len() % 2 == 1 {
                vals.extend_from_within(..);
            }
            if vals.iter().copied().sum::<f32>() > 1e-4 {
                self.dash_array = Some(vals);
            }
        }
        self
    }

    /// Sets an affine transform applied to all points when [`Self::build`] runs.
    pub fn transform(&mut self, transform: PathTransform) {
        self.transform = Some(transform);
    }

    /// Translates the path by `delta`.
    pub fn translate(&mut self, delta: Point<Pixels>) {
        let next = PathTransform::translation(delta.x.0, delta.y.0);
        self.transform = Some(match self.transform {
            Some(prev) => PathTransform {
                tx: prev.tx + next.tx,
                ty: prev.ty + next.ty,
                ..prev
            },
            None => next,
        });
    }

    fn flush_current(&mut self) {
        if self.current.as_ref().is_some_and(|s| !s.points.is_empty())
            && let Some(sub) = self.current.take()
        {
            self.subpaths.push(sub);
        }
    }

    fn current_point(&self) -> [f32; 2] {
        self.current
            .as_ref()
            .and_then(|s| s.points.last().copied())
            .unwrap_or([0.0, 0.0])
    }

    #[inline]
    fn push_raw_point(&mut self, pt: [f32; 2]) {
        if let Some(sub) = &mut self.current {
            if sub.points.last().is_none_or(|p| {
                let dx = p[0] - pt[0];
                let dy = p[1] - pt[1];
                dx * dx + dy * dy > 1e-8
            }) {
                sub.points.push(pt);
            }
        } else {
            self.current = Some(Subpath {
                points: vec![pt],
                closed: false,
            });
        }
    }

    #[inline]
    fn ensure_current_points(&mut self, start: [f32; 2]) -> &mut Vec<[f32; 2]> {
        let sub = self.current.get_or_insert_with(|| Subpath {
            points: Vec::new(),
            closed: false,
        });
        if sub.points.is_empty() {
            sub.points.push(start);
        }
        &mut sub.points
    }

    /// Starts a new subpath at `to`.
    pub fn move_to(&mut self, to: Point<Pixels>) {
        self.flush_current();
        if let Some(cur) = &mut self.current {
            cur.points.clear();
            cur.points.push([to.x.0, to.y.0]);
            cur.closed = false;
        } else {
            self.current = Some(Subpath {
                points: vec![[to.x.0, to.y.0]],
                closed: false,
            });
        }
    }

    /// Appends a straight segment to `to` (starting a subpath if none is active).
    pub fn line_to(&mut self, to: Point<Pixels>) {
        self.push_raw_point([to.x.0, to.y.0]);
    }

    /// Appends a quadratic Bézier curve from the current point to `to` with control point `ctrl`.
    pub fn curve_to(&mut self, to: Point<Pixels>, ctrl: Point<Pixels>) {
        let p0 = self.current_point();
        let p1 = [ctrl.x.0, ctrl.y.0];
        let p2 = [to.x.0, to.y.0];
        let pts = self.ensure_current_points(p0);
        flatten_quad_bezier(p0, p1, p2, CURVE_TOLERANCE, 0, pts);
    }

    /// Appends a cubic Bézier curve from the current point to `to` with control points
    /// `control_a` and `control_b`.
    pub fn cubic_bezier_to(
        &mut self,
        to: Point<Pixels>,
        control_a: Point<Pixels>,
        control_b: Point<Pixels>,
    ) {
        let p0 = self.current_point();
        let p1 = [control_a.x.0, control_a.y.0];
        let p2 = [control_b.x.0, control_b.y.0];
        let p3 = [to.x.0, to.y.0];
        let pts = self.ensure_current_points(p0);
        flatten_cubic_bezier(p0, p1, p2, p3, CURVE_TOLERANCE, 0, pts);
    }

    /// Appends an SVG elliptical arc from the current point to `to`.
    pub fn arc_to(
        &mut self,
        radii: Point<Pixels>,
        x_rotation_deg: Pixels,
        large_arc: bool,
        sweep: bool,
        to: Point<Pixels>,
    ) {
        let p0 = self.current_point();
        let p1 = [to.x.0, to.y.0];
        let pts = self.ensure_current_points(p0);
        flatten_svg_arc(
            p0,
            p1,
            radii.x.0.abs(),
            radii.y.0.abs(),
            x_rotation_deg.0.to_radians(),
            large_arc,
            sweep,
            CURVE_TOLERANCE,
            pts,
        );
    }

    /// Appends a smooth circular arc centered at `center` with `radius` from `start_angle` to
    /// `end_angle` (radians, clockwise from +X in screen coordinates).
    pub fn arc(&mut self, center: Point<Pixels>, radius: Pixels, start_angle: f32, end_angle: f32) {
        let r = radius.0.abs();
        if r <= 1e-4 {
            return;
        }
        let sweep = end_angle - start_angle;
        let max_step = if r > CURVE_TOLERANCE {
            2.0 * (1.0 - (CURVE_TOLERANCE / r).min(0.5)).acos()
        } else {
            std::f32::consts::FRAC_PI_4
        }
        .clamp(0.02, std::f32::consts::FRAC_PI_4);
        let steps = (sweep.abs() / max_step).ceil().max(1.0) as usize;
        let (sin0, cos0) = start_angle.sin_cos();
        let start = [center.x.0 + r * cos0, center.y.0 + r * sin0];
        if self.current.as_ref().is_none_or(|s| s.points.is_empty()) {
            if let Some(sub) = &mut self.current {
                sub.points.clear();
                sub.points.reserve(steps + 1);
                sub.points.push(start);
                sub.closed = false;
            } else {
                let mut points = Vec::with_capacity(steps + 1);
                points.push(start);
                self.current = Some(Subpath {
                    points,
                    closed: false,
                });
            }
        } else {
            if let Some(sub) = &mut self.current {
                sub.points.reserve(steps + 1);
            }
            self.push_raw_point(start);
        }
        let d_angle = sweep / (steps as f32);
        let (sin_d, cos_d) = d_angle.sin_cos();
        let mut rx = r * cos0;
        let mut ry = r * sin0;
        let sub_pts = &mut self.current.as_mut().unwrap().points;
        for i in 1..steps {
            let nx = rx * cos_d - ry * sin_d;
            let ny = rx * sin_d + ry * cos_d;
            rx = nx;
            ry = ny;
            let pt = [center.x.0 + rx, center.y.0 + ry];
            let _ = i;
            if sub_pts.last().is_none_or(|p| {
                let dx = p[0] - pt[0];
                let dy = p[1] - pt[1];
                dx * dx + dy * dy > 1e-8
            }) {
                sub_pts.push(pt);
            }
        }
        let (sin_e, cos_e) = end_angle.sin_cos();
        let end_pt = [center.x.0 + r * cos_e, center.y.0 + r * sin_e];
        if sub_pts.last().is_none_or(|p| {
            let dx = p[0] - end_pt[0];
            let dy = p[1] - end_pt[1];
            dx * dx + dy * dy > 1e-8
        }) {
            sub_pts.push(end_pt);
        }
    }

    /// Appends a closed circular subpath centered at `center` with `radius`.
    pub fn circle(&mut self, center: Point<Pixels>, radius: Pixels) {
        let r = radius.0.abs();
        if r <= 1e-4 {
            return;
        }
        self.move_to(Point::new(Pixels(center.x.0 + r), center.y));
        self.arc(center, radius, 0.0, std::f32::consts::TAU);
        self.close();
    }

    /// Appends a closed rounded rectangle subpath.
    pub fn rounded_rect(&mut self, bounds: Bounds<Pixels>, radius: Pixels) {
        let x0 = bounds.origin.x.0;
        let y0 = bounds.origin.y.0;
        let x1 = x0 + bounds.size.width.0;
        let y1 = y0 + bounds.size.height.0;
        let r = radius.0.clamp(
            0.0,
            (bounds.size.width.0 * 0.5).min(bounds.size.height.0 * 0.5),
        );
        if r <= 1e-4 {
            self.add_polygon(
                &[
                    Point::new(Pixels(x0), Pixels(y0)),
                    Point::new(Pixels(x1), Pixels(y0)),
                    Point::new(Pixels(x1), Pixels(y1)),
                    Point::new(Pixels(x0), Pixels(y1)),
                ],
                true,
            );
            return;
        }
        let frac = std::f32::consts::FRAC_PI_2;
        self.move_to(Point::new(Pixels(x0 + r), Pixels(y0)));
        self.line_to(Point::new(Pixels(x1 - r), Pixels(y0)));
        self.arc(
            Point::new(Pixels(x1 - r), Pixels(y0 + r)),
            Pixels(r),
            -frac,
            0.0,
        );
        self.line_to(Point::new(Pixels(x1), Pixels(y1 - r)));
        self.arc(
            Point::new(Pixels(x1 - r), Pixels(y1 - r)),
            Pixels(r),
            0.0,
            frac,
        );
        self.line_to(Point::new(Pixels(x0 + r), Pixels(y1)));
        self.arc(
            Point::new(Pixels(x0 + r), Pixels(y1 - r)),
            Pixels(r),
            frac,
            std::f32::consts::PI,
        );
        self.line_to(Point::new(Pixels(x0), Pixels(y0 + r)));
        self.arc(
            Point::new(Pixels(x0 + r), Pixels(y0 + r)),
            Pixels(r),
            std::f32::consts::PI,
            std::f32::consts::PI + frac,
        );
        self.close();
    }

    /// Closes the active subpath.
    pub fn close(&mut self) {
        if let Some(sub) = &mut self.current
            && !sub.points.is_empty()
        {
            sub.closed = true;
        }
        self.flush_current();
    }

    /// Appends a polygon/polyline subpath from `points`.
    pub fn add_polygon(&mut self, points: &[Point<Pixels>], closed: bool) {
        if points.is_empty() {
            return;
        }
        self.flush_current();
        let sub = self.current.get_or_insert_with(|| Subpath {
            points: Vec::with_capacity(points.len()),
            closed,
        });
        sub.points.clear();
        sub.closed = closed;
        sub.points.reserve(points.len());
        sub.points.push([points[0].x.0, points[0].y.0]);
        for &p in &points[1..] {
            let pt = [p.x.0, p.y.0];
            let prev = *sub.points.last().unwrap();
            let dx = prev[0] - pt[0];
            let dy = prev[1] - pt[1];
            if dx * dx + dy * dy > 1e-8 {
                sub.points.push(pt);
            }
        }
        self.flush_current();
    }

    /// Tessellates the accumulated subpaths into a GPU-ready analytically anti-aliased [`Path`].
    pub fn build(mut self) -> Result<Path, String> {
        let mut vertices = Vec::new();
        self.tessellate_into(&mut vertices);
        Ok(Path { vertices })
    }

    /// Resets this builder for reuse with a new [`PathStyle`], keeping its internal buffers.
    pub fn reset(&mut self, style: PathStyle) {
        self.style = style;
        self.dash_array = None;
        self.consume_pending();
    }

    /// Consumes all pending contours and any pending affine transform while retaining internal
    /// scratch capacity for the next path built on this builder.
    pub(crate) fn consume_pending(&mut self) {
        if let Some(cur) = &mut self.current {
            cur.points.clear();
            cur.closed = false;
        } else if let Some(mut recycled) = self.subpaths.pop() {
            recycled.points.clear();
            recycled.closed = false;
            self.current = Some(recycled);
        }
        self.subpaths.clear();
        self.transform = None;
    }

    /// Tessellates the accumulated subpaths into `vertices` (which is cleared first).
    ///
    /// Consistently consumes all pending contours (both open and closed/flushed subpaths) and any
    /// pending affine transform on `self` while preserving internal scratch capacity for
    /// subsequent builds. Calling `tessellate_into` again without adding new contours produces an
    /// empty vertex list; appending new contours starts a fresh path without stale transformed
    /// points or a lingering transform.
    pub fn tessellate_into(&mut self, vertices: &mut Vec<PathVertex>) {
        vertices.clear();
        // Fast path: single active subpath without flushing into `self.subpaths`.
        if self.subpaths.is_empty()
            && let Some(mut single) = self.current.take()
        {
            if !single.points.is_empty() {
                if let Some(xf) = self.transform.take() {
                    for p in &mut single.points {
                        *p = xf.apply(*p);
                    }
                }
                match self.style {
                    PathStyle::Fill(opts) => {
                        tessellate_fill_contours(
                            std::slice::from_ref(&single),
                            opts.fill_rule,
                            vertices,
                        );
                    }
                    PathStyle::Stroke(opts) => {
                        if opts.line_width > 0.0 {
                            if let Some(dashes) = &self.dash_array {
                                for dash_pts in dash_polyline(&single.points, single.closed, dashes)
                                {
                                    tessellate_stroke(&dash_pts, false, opts, vertices);
                                }
                            } else {
                                tessellate_stroke(&single.points, single.closed, opts, vertices);
                            }
                        }
                    }
                }
            } else {
                self.transform = None;
            }
            // Keep the `points` Vec capacity for subsequent builds.
            single.points.clear();
            single.closed = false;
            self.current = Some(single);
            return;
        }

        self.flush_current();
        if let Some(xf) = self.transform.take() {
            for sub in &mut self.subpaths {
                for p in &mut sub.points {
                    *p = xf.apply(*p);
                }
            }
        }
        match self.style {
            PathStyle::Fill(opts) => {
                tessellate_fill_contours(&self.subpaths, opts.fill_rule, vertices);
            }
            PathStyle::Stroke(opts) => {
                if opts.line_width > 0.0 {
                    for sub in &self.subpaths {
                        if let Some(dashes) = &self.dash_array {
                            for dash_pts in dash_polyline(&sub.points, sub.closed, dashes) {
                                tessellate_stroke(&dash_pts, false, opts, vertices);
                            }
                        } else {
                            tessellate_stroke(&sub.points, sub.closed, opts, vertices);
                        }
                    }
                }
            }
        }
        // Consistently consume all pending contours while retaining scratch capacity.
        self.consume_pending();
    }

    /// Tessellates into a reusable thread-local vertex buffer and submits directly to `scene`.
    pub(crate) fn paint_into_scene(
        &mut self,
        scene: &mut gedk_platform::Scene,
        color: [f32; 4],
    ) {
        thread_local! {
            static VERTEX_SCRATCH: std::cell::RefCell<Vec<PathVertex>> =
                const { std::cell::RefCell::new(Vec::new()) };
        }
        VERTEX_SCRATCH.with(|cell| {
            let mut verts = cell.borrow_mut();
            self.tessellate_into(&mut verts);
            if !verts.is_empty() {
                scene.insert_path_triangles(&verts, color);
            }
        });
    }
}

fn flatten_quad_bezier(
    p0: [f32; 2],
    p1: [f32; 2],
    p2: [f32; 2],
    tol: f32,
    depth: u32,
    out: &mut Vec<[f32; 2]>,
) {
    let mid_chord = [(p0[0] + p2[0]) * 0.5, (p0[1] + p2[1]) * 0.5];
    let err = (p1[0] - mid_chord[0]).hypot(p1[1] - mid_chord[1]) * 0.5;
    if err <= tol || depth >= 10 {
        out.push(p2);
        return;
    }
    let p01 = [(p0[0] + p1[0]) * 0.5, (p0[1] + p1[1]) * 0.5];
    let p12 = [(p1[0] + p2[0]) * 0.5, (p1[1] + p2[1]) * 0.5];
    let p012 = [(p01[0] + p12[0]) * 0.5, (p01[1] + p12[1]) * 0.5];
    flatten_quad_bezier(p0, p01, p012, tol, depth + 1, out);
    flatten_quad_bezier(p012, p12, p2, tol, depth + 1, out);
}

fn flatten_cubic_bezier(
    p0: [f32; 2],
    p1: [f32; 2],
    p2: [f32; 2],
    p3: [f32; 2],
    tol: f32,
    depth: u32,
    out: &mut Vec<[f32; 2]>,
) {
    let d1 = point_to_line_dist(p1, p0, p3);
    let d2 = point_to_line_dist(p2, p0, p3);
    if d1.max(d2) <= tol || depth >= 10 {
        out.push(p3);
        return;
    }
    let p01 = [(p0[0] + p1[0]) * 0.5, (p0[1] + p1[1]) * 0.5];
    let p12 = [(p1[0] + p2[0]) * 0.5, (p1[1] + p2[1]) * 0.5];
    let p23 = [(p2[0] + p3[0]) * 0.5, (p2[1] + p3[1]) * 0.5];
    let p012 = [(p01[0] + p12[0]) * 0.5, (p01[1] + p12[1]) * 0.5];
    let p123 = [(p12[0] + p23[0]) * 0.5, (p12[1] + p23[1]) * 0.5];
    let p0123 = [(p012[0] + p123[0]) * 0.5, (p012[1] + p123[1]) * 0.5];
    flatten_cubic_bezier(p0, p01, p012, p0123, tol, depth + 1, out);
    flatten_cubic_bezier(p0123, p123, p23, p3, tol, depth + 1, out);
}

fn point_to_line_dist(p: [f32; 2], a: [f32; 2], b: [f32; 2]) -> f32 {
    let dx = b[0] - a[0];
    let dy = b[1] - a[1];
    let len = dx.hypot(dy);
    if len <= 1e-6 {
        return (p[0] - a[0]).hypot(p[1] - a[1]);
    }
    ((p[0] - a[0]) * dy - (p[1] - a[1]) * dx).abs() / len
}

#[allow(clippy::too_many_arguments)]
fn flatten_svg_arc(
    p0: [f32; 2],
    p1: [f32; 2],
    mut rx: f32,
    mut ry: f32,
    phi: f32,
    large_arc: bool,
    sweep: bool,
    tol: f32,
    out: &mut Vec<[f32; 2]>,
) {
    if (p0[0] - p1[0]).hypot(p0[1] - p1[1]) <= 1e-5 {
        return;
    }
    if rx <= 1e-5 || ry <= 1e-5 {
        out.push(p1);
        return;
    }
    let (sin_phi, cos_phi) = phi.sin_cos();
    let dx2 = (p0[0] - p1[0]) * 0.5;
    let dy2 = (p0[1] - p1[1]) * 0.5;
    let x1p = cos_phi * dx2 + sin_phi * dy2;
    let y1p = -sin_phi * dx2 + cos_phi * dy2;

    let rx2 = rx * rx;
    let ry2 = ry * ry;
    let x1p2 = x1p * x1p;
    let y1p2 = y1p * y1p;
    let lambda = x1p2 / rx2 + y1p2 / ry2;
    if lambda > 1.0 {
        let s = lambda.sqrt();
        rx *= s;
        ry *= s;
    }
    let rx2 = rx * rx;
    let ry2 = ry * ry;
    let num = (rx2 * ry2 - rx2 * y1p2 - ry2 * x1p2).max(0.0);
    let den = (rx2 * y1p2 + ry2 * x1p2).max(1e-12);
    let factor = (num / den).sqrt() * if large_arc == sweep { -1.0 } else { 1.0 };
    let cxp = factor * (rx * y1p / ry);
    let cyp = factor * (-ry * x1p / rx);

    let cx = cos_phi * cxp - sin_phi * cyp + (p0[0] + p1[0]) * 0.5;
    let cy = sin_phi * cxp + cos_phi * cyp + (p0[1] + p1[1]) * 0.5;

    let vec_angle = |ux: f32, uy: f32, vx: f32, vy: f32| -> f32 {
        let dot = ux * vx + uy * vy;
        let det = ux * vy - uy * vx;
        det.atan2(dot)
    };
    let vx0 = (x1p - cxp) / rx;
    let vy0 = (y1p - cyp) / ry;
    let vx1 = (-x1p - cxp) / rx;
    let vy1 = (-y1p - cyp) / ry;
    let theta1 = vec_angle(1.0, 0.0, vx0, vy0);
    let mut dtheta = vec_angle(vx0, vy0, vx1, vy1);
    if !sweep && dtheta > 0.0 {
        dtheta -= std::f32::consts::TAU;
    } else if sweep && dtheta < 0.0 {
        dtheta += std::f32::consts::TAU;
    }

    let r_max = rx.max(ry);
    let max_step = if r_max > tol {
        2.0 * (1.0 - (tol / r_max).min(0.5)).acos()
    } else {
        std::f32::consts::FRAC_PI_4
    }
    .clamp(0.02, std::f32::consts::FRAC_PI_4);
    let steps = (dtheta.abs() / max_step).ceil().max(1.0) as usize;
    for i in 1..=steps {
        let t = i as f32 / steps as f32;
        let ang = theta1 + dtheta * t;
        let (sa, ca) = ang.sin_cos();
        let px = cos_phi * (rx * ca) - sin_phi * (ry * sa) + cx;
        let py = sin_phi * (rx * ca) + cos_phi * (ry * sa) + cy;
        out.push([px, py]);
    }
}

fn dash_polyline(pts: &[[f32; 2]], closed: bool, dashes: &[f32]) -> Vec<Vec<[f32; 2]>> {
    if pts.len() < 2 || dashes.is_empty() {
        return Vec::new();
    }
    let seg_count = if closed { pts.len() } else { pts.len() - 1 };
    let mut result: Vec<Vec<[f32; 2]>> = Vec::new();
    let mut active: Vec<[f32; 2]> = Vec::new();
    let mut dash_idx = 0usize;
    let mut remaining = dashes[0];
    let mut drawing = true;

    for i in 0..seg_count {
        let mut a = pts[i];
        let b = pts[(i + 1) % pts.len()];
        let mut seg_len = (b[0] - a[0]).hypot(b[1] - a[1]);
        if seg_len <= 1e-5 {
            continue;
        }
        let dx = (b[0] - a[0]) / seg_len;
        let dy = (b[1] - a[1]) / seg_len;

        if drawing && active.is_empty() {
            active.push(a);
        }

        while seg_len > 1e-5 {
            if remaining <= seg_len {
                let next = [a[0] + dx * remaining, a[1] + dy * remaining];
                if drawing {
                    active.push(next);
                    if active.len() >= 2 {
                        result.push(std::mem::take(&mut active));
                    } else {
                        active.clear();
                    }
                }
                a = next;
                seg_len -= remaining;
                dash_idx = (dash_idx + 1) % dashes.len();
                remaining = dashes[dash_idx].max(1e-4);
                drawing = !drawing;
                if drawing {
                    active.push(a);
                }
            } else {
                if drawing {
                    active.push(b);
                }
                remaining -= seg_len;
                seg_len = 0.0;
            }
        }
    }
    if active.len() >= 2 {
        result.push(active);
    }
    result
}

#[inline]
fn push_tri_verts(out: &mut Vec<PathVertex>, a: PathVertex, b: PathVertex, c: PathVertex) {
    out.push(a);
    out.push(b);
    out.push(c);
}

#[inline]
fn push_solid_tri(out: &mut Vec<PathVertex>, a: [f32; 2], b: [f32; 2], c: [f32; 2]) {
    out.push(PathVertex::new(a[0], a[1]));
    out.push(PathVertex::new(b[0], b[1]));
    out.push(PathVertex::new(c[0], c[1]));
}

/// Emits a non-overlapping outward analytical circular SDF half-cap extending from `center`
/// in unit tangent direction `(dir_x, dir_y)` with radius `half_w`.
fn push_aa_round_half_cap(out: &mut Vec<PathVertex>, center: [f32; 2], dir: [f32; 2], half_w: f32) {
    let r_out = half_w + STROKE_AA_PAD;
    let nx = -dir[1];
    let ny = dir[0];
    // Quad spanning [0, r_out] along `dir` and [-r_out, +r_out] along normal.
    let v0 = PathVertex::aa_disc(
        center[0] - nx * r_out,
        center[1] - ny * r_out,
        0.0,
        -r_out,
        half_w,
    );
    let v1 = PathVertex::aa_disc(
        center[0] + nx * r_out,
        center[1] + ny * r_out,
        0.0,
        r_out,
        half_w,
    );
    let v2 = PathVertex::aa_disc(
        center[0] + dir[0] * r_out + nx * r_out,
        center[1] + dir[1] * r_out + ny * r_out,
        r_out,
        r_out,
        half_w,
    );
    let v3 = PathVertex::aa_disc(
        center[0] + dir[0] * r_out - nx * r_out,
        center[1] + dir[1] * r_out - ny * r_out,
        r_out,
        -r_out,
        half_w,
    );
    push_tri_verts(out, v0, v1, v2);
    push_tri_verts(out, v0, v2, v3);
}

/// Emits an analytical circular SDF disc quad at `center` with radius `half_w` for round joins.
fn push_aa_disc(out: &mut Vec<PathVertex>, center: [f32; 2], half_w: f32) {
    let r_out = half_w + STROKE_AA_PAD;
    let v0 = PathVertex::aa_disc(center[0] - r_out, center[1] - r_out, -r_out, -r_out, half_w);
    let v1 = PathVertex::aa_disc(center[0] + r_out, center[1] - r_out, r_out, -r_out, half_w);
    let v2 = PathVertex::aa_disc(center[0] + r_out, center[1] + r_out, r_out, r_out, half_w);
    let v3 = PathVertex::aa_disc(center[0] - r_out, center[1] + r_out, -r_out, r_out, half_w);
    push_tri_verts(out, v0, v1, v2);
    push_tri_verts(out, v0, v2, v3);
}

#[derive(Default)]
struct TessScratch {
    pts: Vec<[f32; 2]>,
    tangents: Vec<[f32; 2]>,
    normals: Vec<[f32; 2]>,
    join_miter: Vec<Option<[f32; 2]>>,
    edge_normals: Vec<[f32; 2]>,
    prev_idx: Vec<usize>,
    next_idx: Vec<usize>,
}

thread_local! {
    static TESS_SCRATCH: std::cell::RefCell<TessScratch> = std::cell::RefCell::new(TessScratch::default());
}

fn tessellate_stroke(
    raw_pts: &[[f32; 2]],
    closed: bool,
    opts: StrokeOptions,
    out: &mut Vec<PathVertex>,
) {
    TESS_SCRATCH.with(|cell| {
        let mut sc = cell.borrow_mut();
        sc.pts.clear();
        for &p in raw_pts {
            if sc.pts.last().is_none_or(|prev| {
                let dx = p[0] - prev[0];
                let dy = p[1] - prev[1];
                dx * dx + dy * dy > 1e-8
            }) {
                sc.pts.push(p);
            }
        }
        if closed && sc.pts.len() >= 2 {
            let first = sc.pts[0];
            let last = *sc.pts.last().unwrap();
            let dx = first[0] - last[0];
            let dy = first[1] - last[1];
            if dx * dx + dy * dy <= 1e-8 {
                sc.pts.pop();
            }
        }
        let n_pts = sc.pts.len();
        if n_pts < 2 {
            if n_pts == 1 && opts.line_cap == LineCap::Round {
                push_aa_disc(out, sc.pts[0], opts.line_width * 0.5);
            }
            return;
        }

        let half_w = opts.line_width * 0.5;
        let outer_half = half_w + STROKE_AA_PAD;
        let seg_count = if closed { n_pts } else { n_pts - 1 };
        out.reserve(seg_count * 6 + 12);

        sc.tangents.clear();
        sc.normals.clear();
        sc.tangents.reserve(seg_count);
        sc.normals.reserve(seg_count);
        for i in 0..seg_count {
            let p0 = sc.pts[i];
            let p1 = sc.pts[(i + 1) % n_pts];
            let dx = p1[0] - p0[0];
            let dy = p1[1] - p0[1];
            let len = (dx * dx + dy * dy).sqrt().max(1e-6);
            let inv_len = 1.0 / len;
            let tx = dx * inv_len;
            let ty = dy * inv_len;
            sc.tangents.push([tx, ty]);
            sc.normals.push([-ty, tx]);
        }

        let miter_limit = opts.miter_limit.max(1.0);
        sc.join_miter.clear();
        sc.join_miter.resize(n_pts, None);
        for i in 0..n_pts {
            let has_join = closed || (i > 0 && i + 1 < n_pts);
            if !has_join {
                continue;
            }
            let prev_seg = if i == 0 { seg_count - 1 } else { i - 1 };
            let next_seg = i % seg_count;
            let n0 = sc.normals[prev_seg];
            let n1 = sc.normals[next_seg];
            let dot = (n0[0] * n1[0] + n0[1] * n1[1]).clamp(-1.0, 1.0);
            let cos_half = ((1.0 + dot) * 0.5).max(0.0).sqrt();
            if cos_half > 0.35 && (1.0 / cos_half) <= miter_limit {
                let bx = n0[0] + n1[0];
                let by = n0[1] + n1[1];
                let blen = (bx * bx + by * by).sqrt();
                if blen > 1e-5 {
                    let scale = outer_half / (cos_half * blen);
                    sc.join_miter[i] = Some([bx * scale, by * scale]);
                }
            }
        }

        for i in 0..seg_count {
            let i0 = i;
            let i1 = (i + 1) % n_pts;
            let mut s0 = sc.pts[i0];
            let mut s1 = sc.pts[i1];
            let t = sc.tangents[i];
            let n = sc.normals[i];

            if !closed && opts.line_cap == LineCap::Square {
                if i == 0 {
                    s0 = [s0[0] - t[0] * half_w, s0[1] - t[1] * half_w];
                }
                if i + 1 == seg_count {
                    s1 = [s1[0] + t[0] * half_w, s1[1] + t[1] * half_w];
                }
            }

            let off0 = sc.join_miter[i0].unwrap_or([n[0] * outer_half, n[1] * outer_half]);
            let off1 = sc.join_miter[i1].unwrap_or([n[0] * outer_half, n[1] * outer_half]);

            let a = PathVertex::aa_stroke(s0[0] - off0[0], s0[1] - off0[1], -outer_half, half_w);
            let b = PathVertex::aa_stroke(s0[0] + off0[0], s0[1] + off0[1], outer_half, half_w);
            let c = PathVertex::aa_stroke(s1[0] + off1[0], s1[1] + off1[1], outer_half, half_w);
            let d = PathVertex::aa_stroke(s1[0] - off1[0], s1[1] - off1[1], -outer_half, half_w);
            push_tri_verts(out, a, b, c);
            push_tri_verts(out, a, c, d);

            if (closed || i + 1 < seg_count) && sc.join_miter[i1].is_none() {
                match opts.line_join {
                    LineJoin::Round | LineJoin::Miter | LineJoin::Bevel => {
                        push_aa_disc(out, sc.pts[i1], half_w);
                    }
                }
            }
        }

        if !closed && opts.line_cap == LineCap::Round {
            let t0 = sc.tangents[0];
            let t_last = sc.tangents[seg_count - 1];
            push_aa_round_half_cap(out, sc.pts[0], [-t0[0], -t0[1]], half_w);
            push_aa_round_half_cap(out, sc.pts[n_pts - 1], t_last, half_w);
        }
    });
}

/// Offsets a closed contour by `dist` logical pixels along its outward normals (negative
/// insets it), using miter joins clamped to twice `dist`. `ccw` is the filled-side orientation.
fn offset_contour(pts: &[[f32; 2]], ccw: bool, dist: f32) -> Vec<[f32; 2]> {
    let n = pts.len();
    let sign = if ccw { 1.0 } else { -1.0 };
    TESS_SCRATCH.with(|cell| {
        let mut sc = cell.borrow_mut();
        sc.edge_normals.clear();
        sc.edge_normals.reserve(n);
        for i in 0..n {
            let a = pts[i];
            let b = pts[(i + 1) % n];
            let dx = b[0] - a[0];
            let dy = b[1] - a[1];
            let len = (dx * dx + dy * dy).sqrt();
            if len <= 1e-5 {
                sc.edge_normals.push([0.0, 0.0]);
            } else {
                let inv = sign / len;
                sc.edge_normals.push([dy * inv, -dx * inv]);
            }
        }
        let mut out = Vec::with_capacity(n);
        for (i, pt) in pts.iter().enumerate() {
            let n_prev = sc.edge_normals[(i + n - 1) % n];
            let n_curr = sc.edge_normals[i];
            let bx = n_prev[0] + n_curr[0];
            let by = n_prev[1] + n_curr[1];
            let blen = (bx * bx + by * by).sqrt();
            let offset = if blen > 1e-4 {
                let dot = (n_prev[0] * n_curr[0] + n_prev[1] * n_curr[1]).clamp(-1.0, 1.0);
                let cos_half = ((1.0 + dot) * 0.5).max(0.25).sqrt();
                let scale = (dist / cos_half).clamp(-2.0 * dist.abs(), 2.0 * dist.abs()) / blen;
                [bx * scale, by * scale]
            } else {
                [n_curr[0] * dist, n_curr[1] * dist]
            };
            out.push([pt[0] + offset[0], pt[1] + offset[1]]);
        }
        out
    })
}

/// Insets a filled contour by [`FILL_AA_FEATHER`], or returns `None` when the contour is too
/// thin for that (an inset edge would reverse or the orientation would flip), in which case the
/// interior keeps the original contour.
fn inset_fill_contour(pts: &[[f32; 2]], ccw: bool) -> Option<Vec<[f32; 2]>> {
    let inset = offset_contour(pts, ccw, -FILL_AA_FEATHER);
    let n = pts.len();
    for i in 0..n {
        let j = (i + 1) % n;
        let (ox, oy) = (pts[j][0] - pts[i][0], pts[j][1] - pts[i][1]);
        let (ix, iy) = (inset[j][0] - inset[i][0], inset[j][1] - inset[i][1]);
        if ox * ix + oy * iy <= 0.0 {
            return None;
        }
    }
    (signed_area2(pts).signum() == signed_area2(&inset).signum()).then_some(inset)
}

/// Emits the AA fringe for one contour between `inner` (at signed edge distance `inner_dist`,
/// `-FILL_AA_FEATHER` when the interior was inset, else `0`) and the contour offset outwards by
/// [`FILL_AA_FEATHER`]. The shader turns the interpolated distance into box-filter coverage.
fn push_fill_aa_fringe(
    edge: &[[f32; 2]],
    inner: &[[f32; 2]],
    inner_dist: f32,
    ccw: bool,
    out: &mut Vec<PathVertex>,
) {
    let n = edge.len();
    if n < 3 || inner.len() != n {
        return;
    }
    let outer = offset_contour(edge, ccw, FILL_AA_FEATHER);
    out.reserve(n * 6);
    for i in 0..n {
        let j = (i + 1) % n;
        let p0 = PathVertex::aa_edge(inner[i][0], inner[i][1], inner_dist);
        let p1 = PathVertex::aa_edge(inner[j][0], inner[j][1], inner_dist);
        let q1 = PathVertex::aa_edge(outer[j][0], outer[j][1], FILL_AA_FEATHER);
        let q0 = PathVertex::aa_edge(outer[i][0], outer[i][1], FILL_AA_FEATHER);
        push_tri_verts(out, p0, p1, q1);
        push_tri_verts(out, p0, q1, q0);
    }
}

/// Inset interior contour for `pts` plus the fringe's inner distance.
fn fill_interior(pts: &[[f32; 2]], ccw: bool) -> (Vec<[f32; 2]>, f32) {
    match inset_fill_contour(pts, ccw) {
        Some(inset) => (inset, -FILL_AA_FEATHER),
        None => (pts.to_vec(), 0.0),
    }
}

#[inline]
fn cross2(a: [f32; 2], b: [f32; 2], c: [f32; 2]) -> f32 {
    (b[0] - a[0]) * (c[1] - a[1]) - (b[1] - a[1]) * (c[0] - a[0])
}

fn point_in_triangle(p: [f32; 2], a: [f32; 2], b: [f32; 2], c: [f32; 2]) -> bool {
    let c1 = cross2(a, b, p);
    let c2 = cross2(b, c, p);
    let c3 = cross2(c, a, p);
    let has_neg = c1 < -1e-5 || c2 < -1e-5 || c3 < -1e-5;
    let has_pos = c1 > 1e-5 || c2 > 1e-5 || c3 > 1e-5;
    !(has_neg && has_pos)
}

fn signed_area2(pts: &[[f32; 2]]) -> f32 {
    let mut area2 = 0.0_f32;
    for i in 0..pts.len() {
        let a = pts[i];
        let b = pts[(i + 1) % pts.len()];
        area2 += a[0] * b[1] - b[0] * a[1];
    }
    area2
}

fn clean_contour(raw_pts: &[[f32; 2]]) -> Vec<[f32; 2]> {
    let mut pts: Vec<[f32; 2]> = raw_pts.to_vec();
    while pts.len() >= 2 {
        let first = pts[0];
        let last = pts[pts.len() - 1];
        if (first[0] - last[0]).hypot(first[1] - last[1]) <= 1e-4 {
            pts.pop();
        } else {
            break;
        }
    }
    pts
}

fn point_in_polygon(p: [f32; 2], poly: &[[f32; 2]]) -> bool {
    let mut inside = false;
    let n = poly.len();
    if n < 3 {
        return false;
    }
    let mut j = n - 1;
    for i in 0..n {
        let pi = poly[i];
        let pj = poly[j];
        let cond = (pi[1] > p[1]) != (pj[1] > p[1]);
        if cond {
            let x_int = pj[0] + (p[1] - pj[1]) * (pi[0] - pj[0]) / (pi[1] - pj[1]);
            if p[0] < x_int {
                inside = !inside;
            }
        }
        j = i;
    }
    inside
}

/// Bridges a CW hole contour into a CCW outer contour along a mutually visible vertex pair
/// (Eberly's ear-clipping hole elimination), returning the combined simple CCW contour.
fn bridge_hole_into_outer(outer: &[[f32; 2]], hole: &[[f32; 2]]) -> Vec<[f32; 2]> {
    let (m_idx, &m) = hole
        .iter()
        .enumerate()
        .max_by(|(_, a), (_, b)| a[0].total_cmp(&b[0]).then_with(|| a[1].total_cmp(&b[1])))
        .expect("hole has >= 3 vertices");

    let mut best_x = f32::INFINITY;
    let mut best_edge_start = 0usize;
    let mut best_is_vertex = false;
    let mut best_vertex_idx = 0usize;
    let n = outer.len();
    for i in 0..n {
        let a = outer[i];
        let b = outer[(i + 1) % n];
        if (a[1] - m[1]).abs() <= 1e-5 && a[0] >= m[0] && a[0] < best_x {
            best_x = a[0];
            best_is_vertex = true;
            best_vertex_idx = i;
            best_edge_start = i;
            continue;
        }
        if (a[1] <= m[1] && b[1] > m[1]) || (b[1] <= m[1] && a[1] > m[1]) {
            let t = (m[1] - a[1]) / (b[1] - a[1]);
            let ix = a[0] + t * (b[0] - a[0]);
            if ix >= m[0] - 1e-5 && ix < best_x {
                best_x = ix;
                best_is_vertex = false;
                best_edge_start = i;
            }
        }
    }

    let p_idx = if best_is_vertex {
        best_vertex_idx
    } else if best_x.is_finite() {
        let a_idx = best_edge_start;
        let b_idx = (best_edge_start + 1) % n;
        let cand_idx = if outer[a_idx][0] >= outer[b_idx][0] {
            a_idx
        } else {
            b_idx
        };
        let i_pt = [best_x, m[1]];
        let p_pt = outer[cand_idx];

        let mut chosen = cand_idx;
        let mut best_tan = f32::INFINITY;
        let mut best_dist2 = f32::INFINITY;
        for k in 0..n {
            if k == cand_idx {
                continue;
            }
            let prev = outer[(k + n - 1) % n];
            let curr = outer[k];
            let next = outer[(k + 1) % n];
            if cross2(prev, curr, next) < -1e-5 && point_in_triangle(curr, m, i_pt, p_pt) {
                let dx = (curr[0] - m[0]).max(1e-6);
                let dy = (curr[1] - m[1]).abs();
                let tan = dy / dx;
                let dist2 = dx * dx + dy * dy;
                if tan < best_tan - 1e-5 || ((tan - best_tan).abs() <= 1e-5 && dist2 < best_dist2) {
                    best_tan = tan;
                    best_dist2 = dist2;
                    chosen = k;
                }
            }
        }
        chosen
    } else {
        outer
            .iter()
            .enumerate()
            .min_by(|(_, a), (_, b)| {
                let da = (a[0] - m[0]).powi(2) + (a[1] - m[1]).powi(2);
                let db = (b[0] - m[0]).powi(2) + (b[1] - m[1]).powi(2);
                da.total_cmp(&db)
            })
            .map(|(i, _)| i)
            .unwrap_or(0)
    };

    let mut merged = Vec::with_capacity(outer.len() + hole.len() + 2);
    merged.extend_from_slice(&outer[..=p_idx]);
    for offset in 0..=hole.len() {
        merged.push(hole[(m_idx + offset) % hole.len()]);
    }
    merged.extend_from_slice(&outer[p_idx..]);
    merged
}

fn tessellate_fill_contours(subpaths: &[Subpath], rule: FillRule, out: &mut Vec<PathVertex>) {
    struct Contour {
        pts: Vec<[f32; 2]>,
        abs_area2: f32,
        winding: i32,
    }

    let mut contours: Vec<Contour> = Vec::new();
    for sub in subpaths {
        let pts = clean_contour(&sub.points);
        if pts.len() < 3 {
            continue;
        }
        let area2 = signed_area2(&pts);
        if area2.abs() <= 1e-6 {
            continue;
        }
        contours.push(Contour {
            pts,
            abs_area2: area2.abs(),
            winding: if area2 > 0.0 { 1 } else { -1 },
        });
    }
    if contours.is_empty() {
        return;
    }
    if contours.len() == 1 {
        let ccw = contours[0].winding > 0;
        let (interior, inner_dist) = fill_interior(&contours[0].pts, ccw);
        tessellate_fill_clean(&interior, ccw, out);
        push_fill_aa_fringe(&contours[0].pts, &interior, inner_dist, ccw, out);
        return;
    }

    let n = contours.len();
    #[derive(Clone, Copy, PartialEq, Eq)]
    enum Role {
        Outer,
        Hole(usize),
        Skip,
    }
    let mut roles = vec![Role::Outer; n];
    for i in 0..n {
        let probe = contours[i].pts[0];
        let mut containers: Vec<usize> = Vec::new();
        for j in 0..n {
            if i == j {
                continue;
            }
            if contours[j].abs_area2 > contours[i].abs_area2
                && point_in_polygon(probe, &contours[j].pts)
            {
                containers.push(j);
            }
        }
        containers.sort_by(|&a, &b| contours[a].abs_area2.total_cmp(&contours[b].abs_area2));
        match rule {
            FillRule::EvenOdd => {
                if containers.len() % 2 == 1 {
                    roles[i] = Role::Hole(containers[0]);
                } else {
                    roles[i] = Role::Outer;
                }
            }
            FillRule::NonZero => {
                let outer_winding: i32 = containers.iter().map(|&j| contours[j].winding).sum();
                if outer_winding == 0 {
                    roles[i] = Role::Outer;
                } else if outer_winding + contours[i].winding == 0 {
                    roles[i] = Role::Hole(containers[0]);
                } else {
                    roles[i] = Role::Skip;
                }
            }
        }
    }

    for outer_idx in 0..n {
        if roles[outer_idx] != Role::Outer {
            continue;
        }
        let mut orig_outer = contours[outer_idx].pts.clone();
        if signed_area2(&orig_outer) < 0.0 {
            orig_outer.reverse();
        }
        let (mut outer_pts, outer_dist) = fill_interior(&orig_outer, true);
        let inset_outer = outer_pts.clone();
        // (original hole, inset hole interior boundary, fringe inner distance)
        let mut child_holes: Vec<(Vec<[f32; 2]>, Vec<[f32; 2]>, f32)> = (0..n)
            .filter(|&k| roles[k] == Role::Hole(outer_idx))
            .map(|k| {
                let mut h = contours[k].pts.clone();
                if signed_area2(&h) > 0.0 {
                    h.reverse();
                }
                // Reversed holes run clockwise, so `ccw = true` flips their normals to point
                // into the hole, away from the filled region.
                let (inset, dist) = fill_interior(&h, true);
                (h, inset, dist)
            })
            .collect();
        child_holes.sort_by(|a, b| {
            let max_ax = a.1.iter().map(|p| p[0]).fold(f32::NEG_INFINITY, f32::max);
            let max_bx = b.1.iter().map(|p| p[0]).fold(f32::NEG_INFINITY, f32::max);
            max_bx.total_cmp(&max_ax)
        });
        for (_, inset_hole, _) in &child_holes {
            outer_pts = bridge_hole_into_outer(&outer_pts, inset_hole);
        }
        tessellate_fill_clean(&outer_pts, true, out);
        push_fill_aa_fringe(&orig_outer, &inset_outer, outer_dist, true, out);
        for (hole, inset_hole, dist) in &child_holes {
            push_fill_aa_fringe(hole, inset_hole, *dist, true, out);
        }
    }
}

fn tessellate_fill_clean(pts: &[[f32; 2]], ccw: bool, out: &mut Vec<PathVertex>) {
    let n = pts.len();
    if n < 3 {
        return;
    }
    if n == 3 {
        push_solid_tri(out, pts[0], pts[1], pts[2]);
        return;
    }
    out.reserve((n - 2) * 3);

    // O(n) fast path for convex polygons (circles, rounded rects, regular polygons).
    let mut is_convex_poly = true;
    for i in 0..n {
        let a = pts[if i == 0 { n - 1 } else { i - 1 }];
        let b = pts[i];
        let c = pts[if i + 1 == n { 0 } else { i + 1 }];
        let turn = cross2(a, b, c);
        if (ccw && turn < -1e-6) || (!ccw && turn > 1e-6) {
            is_convex_poly = false;
            break;
        }
    }
    if is_convex_poly {
        let p0 = pts[0];
        for i in 1..(n - 1) {
            push_solid_tri(out, p0, pts[i], pts[i + 1]);
        }
        return;
    }

    TESS_SCRATCH.with(|cell| {
        let mut sc = cell.borrow_mut();
        sc.prev_idx.clear();
        sc.next_idx.clear();
        sc.prev_idx.reserve(n);
        sc.next_idx.reserve(n);
        for i in 0..n {
            sc.prev_idx.push(if i == 0 { n - 1 } else { i - 1 });
            sc.next_idx.push(if i + 1 == n { 0 } else { i + 1 });
        }

        let mut remaining = n;
        let mut curr = 0usize;
        let mut since_clip = 0usize;
        while remaining > 3 && since_clip < remaining {
            let prev = sc.prev_idx[curr];
            let next = sc.next_idx[curr];
            let a = pts[prev];
            let b = pts[curr];
            let c = pts[next];
            let turn = cross2(a, b, c);
            let is_convex = if ccw { turn > 1e-6 } else { turn < -1e-6 };
            if is_convex {
                let min_x = a[0].min(b[0]).min(c[0]) - 1e-5;
                let max_x = a[0].max(b[0]).max(c[0]) + 1e-5;
                let min_y = a[1].min(b[1]).min(c[1]) - 1e-5;
                let max_y = a[1].max(b[1]).max(c[1]) + 1e-5;
                let mut contains_other = false;
                let mut other = sc.next_idx[next];
                while other != prev {
                    let p = pts[other];
                    if p[0] >= min_x && p[0] <= max_x && p[1] >= min_y && p[1] <= max_y {
                        let coincides = ((p[0] - a[0]).abs() <= 1e-5
                            && (p[1] - a[1]).abs() <= 1e-5)
                            || ((p[0] - b[0]).abs() <= 1e-5 && (p[1] - b[1]).abs() <= 1e-5)
                            || ((p[0] - c[0]).abs() <= 1e-5 && (p[1] - c[1]).abs() <= 1e-5);
                        if !coincides && point_in_triangle(p, a, b, c) {
                            contains_other = true;
                            break;
                        }
                    }
                    other = sc.next_idx[other];
                }
                if !contains_other {
                    push_solid_tri(out, a, b, c);
                    sc.next_idx[prev] = next;
                    sc.prev_idx[next] = prev;
                    remaining -= 1;
                    curr = next;
                    since_clip = 0;
                    continue;
                }
            }
            curr = next;
            since_clip += 1;
        }

        if remaining == 3 {
            let prev = sc.prev_idx[curr];
            let next = sc.next_idx[curr];
            push_solid_tri(out, pts[prev], pts[curr], pts[next]);
        } else if remaining > 3 {
            let p0 = pts[curr];
            let mut v = sc.next_idx[curr];
            for _ in 0..(remaining - 2) {
                let vn = sc.next_idx[v];
                push_solid_tri(out, p0, pts[v], pts[vn]);
                v = vn;
            }
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::geometry::{point, px};

    fn total_solid_triangle_area(path: &Path) -> f32 {
        path.vertices()
            .as_chunks::<3>()
            .0
            .iter()
            .filter(|tri| tri[0].aa_half_width >= 0.0)
            .map(|tri| {
                let a = [tri[0].x, tri[0].y];
                let b = [tri[1].x, tri[1].y];
                let c = [tri[2].x, tri[2].y];
                cross2(a, b, c).abs() * 0.5
            })
            .sum()
    }

    fn path_covers_point_solid(path: &Path, p: [f32; 2]) -> bool {
        path.vertices()
            .as_chunks::<3>()
            .0
            .iter()
            .filter(|tri| tri[0].aa_half_width >= 0.0)
            .any(|tri| {
                point_in_triangle(
                    p,
                    [tri[0].x, tri[0].y],
                    [tri[1].x, tri[1].y],
                    [tri[2].x, tri[2].y],
                )
            })
    }

    #[test]
    fn filled_polygon_and_stroked_arc_tessellate_with_aa_metadata() {
        let mut fill = PathBuilder::fill();
        fill.add_polygon(
            &[
                point(px(0.0), px(0.0)),
                point(px(20.0), px(0.0)),
                point(px(20.0), px(20.0)),
                point(px(10.0), px(10.0)),
                point(px(0.0), px(20.0)),
            ],
            true,
        );
        let filled = fill.build().expect("fill build");
        assert_eq!(filled.vertices().len() % 3, 0);
        let solid_verts = filled
            .vertices()
            .iter()
            .filter(|v| v.aa_half_width == 0.0)
            .count();
        let fringe_verts = filled
            .vertices()
            .iter()
            .filter(|v| v.aa_half_width < 0.0)
            .count();
        assert_eq!(solid_verts, 9); // 5-gon -> 3 interior triangles -> 9 vertices
        assert_eq!(fringe_verts, 30); // 5 edges -> 10 AA fringe triangles -> 30 vertices

        let mut stroke =
            PathBuilder::stroke(px(1.0)).with_style(PathStyle::Stroke(StrokeOptions {
                line_width: 1.0,
                line_cap: LineCap::Round,
                line_join: LineJoin::Round,
                miter_limit: 4.0,
            }));
        stroke.arc(
            point(px(50.0), px(50.0)),
            px(24.0),
            0.0,
            std::f32::consts::PI,
        );
        let stroked = stroke.build().expect("stroke build");
        assert!(!stroked.is_empty());
        assert_eq!(stroked.vertices().len() % 3, 0);
        assert!(stroked.vertices().iter().all(|v| v.aa_half_width > 0.0));
    }

    #[test]
    fn bezier_curves_svg_arcs_and_dashes_produce_valid_geometry() {
        let mut pb = PathBuilder::stroke(px(0.75)).dash_array(&[px(4.0), px(2.0)]);
        pb.move_to(point(px(0.0), px(0.0)));
        pb.curve_to(point(px(40.0), px(0.0)), point(px(20.0), px(25.0)));
        pb.cubic_bezier_to(
            point(px(80.0), px(0.0)),
            point(px(50.0), px(-25.0)),
            point(px(70.0), px(25.0)),
        );
        pb.arc_to(
            point(px(20.0), px(12.0)),
            px(0.0),
            false,
            true,
            point(px(120.0), px(0.0)),
        );
        let path = pb.build().expect("dashed curve build");
        assert!(path.vertices().len() >= 36);
        assert_eq!(path.vertices().len() % 3, 0);
        assert!(
            path.vertices()
                .iter()
                .all(|v| (v.aa_half_width - 0.375).abs() < 1e-4)
        );
    }

    #[test]
    fn fill_rule_even_odd_and_non_zero_honor_holes() {
        let outer = [
            point(px(0.0), px(0.0)),
            point(px(100.0), px(0.0)),
            point(px(100.0), px(100.0)),
            point(px(0.0), px(100.0)),
        ];
        let inner_same_winding = [
            point(px(30.0), px(30.0)),
            point(px(70.0), px(30.0)),
            point(px(70.0), px(70.0)),
            point(px(30.0), px(70.0)),
        ];
        let inner_opposite_winding = [
            point(px(30.0), px(30.0)),
            point(px(30.0), px(70.0)),
            point(px(70.0), px(70.0)),
            point(px(70.0), px(30.0)),
        ];

        let mut eo = PathBuilder::fill().with_style(PathStyle::Fill(FillOptions {
            fill_rule: FillRule::EvenOdd,
        }));
        eo.add_polygon(&outer, true);
        eo.add_polygon(&inner_same_winding, true);
        let eo_path = eo.build().expect("even-odd build");
        assert!(!path_covers_point_solid(&eo_path, [50.0, 50.0]));
        assert!(path_covers_point_solid(&eo_path, [10.0, 50.0]));
        // The solid interior is inset by the AA feather; the fringe covers the rest.
        let f = 2.0 * FILL_AA_FEATHER;
        let expected_ring_area = (100.0 - f) * (100.0 - f) - (40.0 + f) * (40.0 + f);
        assert!((total_solid_triangle_area(&eo_path) - expected_ring_area).abs() < 1.0);

        let mut nz_same = PathBuilder::fill().with_style(PathStyle::Fill(FillOptions {
            fill_rule: FillRule::NonZero,
        }));
        nz_same.add_polygon(&outer, true);
        nz_same.add_polygon(&inner_same_winding, true);
        let nz_same_path = nz_same.build().expect("non-zero same winding build");
        assert!(path_covers_point_solid(&nz_same_path, [50.0, 50.0]));
        assert!((total_solid_triangle_area(&nz_same_path) - (100.0 - f) * (100.0 - f)).abs() < 1.0);

        let mut nz_opp = PathBuilder::fill().with_style(PathStyle::Fill(FillOptions {
            fill_rule: FillRule::NonZero,
        }));
        nz_opp.add_polygon(&outer, true);
        nz_opp.add_polygon(&inner_opposite_winding, true);
        let nz_opp_path = nz_opp.build().expect("non-zero opposite winding build");
        assert!(!path_covers_point_solid(&nz_opp_path, [50.0, 50.0]));
        assert!((total_solid_triangle_area(&nz_opp_path) - expected_ring_area).abs() < 1.0);
    }

    #[test]
    fn transformed_multi_subpath_stroke_applies_transform_once() {
        let build_multi_stroke = |offset: f32, tx: f32| {
            let mut pb = PathBuilder::stroke(px(2.0));
            for y in [8.0, 20.0] {
                pb.move_to(point(px(10.0 + offset), px(y)));
                pb.line_to(point(px(20.0 + offset), px(y)));
            }
            if tx != 0.0 {
                pb.transform(PathTransform::translation(tx, 0.0));
            }
            pb.build().expect("multi-subpath stroke")
        };

        let reference = build_multi_stroke(32.0, 0.0);
        let transformed = build_multi_stroke(0.0, 32.0);
        let ref_min_x = reference
            .vertices()
            .iter()
            .map(|v| v.x)
            .reduce(f32::min)
            .expect("ref vertices");
        let xf_min_x = transformed
            .vertices()
            .iter()
            .map(|v| v.x)
            .reduce(f32::min)
            .expect("transformed vertices");
        assert!((ref_min_x - 42.0).abs() < 1e-4, "ref_min_x={ref_min_x}");
        assert!(
            (xf_min_x - ref_min_x).abs() < 1e-4,
            "expected transformed min_x={ref_min_x}, got {xf_min_x}"
        );
        assert_eq!(reference.vertices().len(), transformed.vertices().len());
        for (a, b) in reference.vertices().iter().zip(transformed.vertices()) {
            assert!((a.x - b.x).abs() < 1e-4 && (a.y - b.y).abs() < 1e-4);
        }

        // Reusable `tessellate_into` consistently consumes all pending contours and the transform
        // on both single-open and flushed/multi-subpath branches.
        let mut reusable = PathBuilder::stroke(px(2.0));
        for y in [8.0, 20.0] {
            reusable.move_to(point(px(10.0), px(y)));
            reusable.line_to(point(px(20.0), px(y)));
        }
        reusable.transform(PathTransform::translation(32.0, 0.0));
        let mut first = Vec::new();
        let mut second = Vec::new();
        reusable.tessellate_into(&mut first);
        reusable.tessellate_into(&mut second);
        let first_min_x = first.iter().map(|v| v.x).reduce(f32::min).unwrap();
        assert!((first_min_x - 42.0).abs() < 1e-4);
        assert!(
            second.is_empty(),
            "second tessellate_into after multi-subpath consumption must be empty"
        );

        // Appending fresh geometry after multi-subpath tessellation starts a clean path with no
        // stale old points and no stale transform.
        reusable.move_to(point(px(5.0), px(12.0)));
        reusable.line_to(point(px(15.0), px(12.0)));
        let mut third = Vec::new();
        reusable.tessellate_into(&mut third);
        let third_min_x = third.iter().map(|v| v.x).reduce(f32::min).unwrap();
        let third_max_x = third.iter().map(|v| v.x).reduce(f32::max).unwrap();
        assert!(
            (third_min_x - 5.0).abs() < 1e-4,
            "third_min_x={third_min_x}"
        );
        assert!(
            (third_max_x - 15.0).abs() < 1e-4,
            "third_max_x={third_max_x}"
        );

        // Single open contour behaves identically on repeated tessellation.
        let mut single_open = PathBuilder::stroke(px(2.0));
        single_open.move_to(point(px(10.0), px(8.0)));
        single_open.line_to(point(px(20.0), px(8.0)));
        single_open.transform(PathTransform::translation(32.0, 0.0));
        single_open.tessellate_into(&mut first);
        single_open.tessellate_into(&mut second);
        let single_min_x = first.iter().map(|v| v.x).reduce(f32::min).unwrap();
        assert!((single_min_x - 42.0).abs() < 1e-4);
        assert!(
            second.is_empty(),
            "second tessellate_into after single-open consumption must be empty"
        );
    }

    #[test]
    fn transformed_closed_contours_apply_transform_once() {
        let xf = PathTransform {
            m11: 2.0,
            m12: 0.0,
            m21: 0.0,
            m22: 2.0,
            tx: 4.0,
            ty: 6.0,
        };
        // Single closed contour (flushed into `self.subpaths` by `close()`).
        let mut single = PathBuilder::fill();
        single.transform(xf);
        single.move_to(point(px(4.0), px(4.0)));
        single.line_to(point(px(8.0), px(4.0)));
        single.line_to(point(px(8.0), px(8.0)));
        single.line_to(point(px(4.0), px(8.0)));
        single.close();
        let single_path = single.build().expect("single closed contour");
        let solid_min_x = single_path
            .vertices()
            .iter()
            .filter(|v| v.aa_half_width == 0.0)
            .map(|v| v.x)
            .reduce(f32::min)
            .unwrap();
        let solid_max_x = single_path
            .vertices()
            .iter()
            .filter(|v| v.aa_half_width == 0.0)
            .map(|v| v.x)
            .reduce(f32::max)
            .unwrap();
        assert!(
            (solid_min_x - (12.0 + FILL_AA_FEATHER)).abs() < 1e-4,
            "solid_min_x={solid_min_x}"
        );
        assert!(
            (solid_max_x - (20.0 - FILL_AA_FEATHER)).abs() < 1e-4,
            "solid_max_x={solid_max_x}"
        );

        // Multiple closed contours.
        let mut multi = PathBuilder::fill();
        multi.transform(xf);
        for &(x0, y0, x1, y1) in &[(4.0, 4.0, 8.0, 8.0), (10.0, 10.0, 14.0, 14.0)] {
            multi.move_to(point(px(x0), px(y0)));
            multi.line_to(point(px(x1), px(y0)));
            multi.line_to(point(px(x1), px(y1)));
            multi.line_to(point(px(x0), px(y1)));
            multi.close();
        }
        let multi_path = multi.build().expect("multi closed contours");
        let multi_min_x = multi_path
            .vertices()
            .iter()
            .filter(|v| v.aa_half_width == 0.0)
            .map(|v| v.x)
            .reduce(f32::min)
            .unwrap();
        let multi_max_x = multi_path
            .vertices()
            .iter()
            .filter(|v| v.aa_half_width == 0.0)
            .map(|v| v.x)
            .reduce(f32::max)
            .unwrap();
        assert!(
            (multi_min_x - (12.0 + FILL_AA_FEATHER)).abs() < 1e-4,
            "multi_min_x={multi_min_x}"
        );
        assert!(
            (multi_max_x - (32.0 - FILL_AA_FEATHER)).abs() < 1e-4,
            "multi_max_x={multi_max_x}"
        );
    }

    #[test]
    fn reusable_builder_preserves_retained_point_capacity_across_move_to_and_add_polygon() {
        let mut pb = PathBuilder::stroke(px(1.5));
        let mut verts = Vec::new();
        let pts: Vec<_> = (0..40)
            .map(|i| {
                let a = (i as f32 / 40.0) * 3.0;
                point(px(64.0 + 25.0 * a.cos()), px(64.0 + 25.0 * a.sin()))
            })
            .collect();

        // Warm up open `move_to` + `line_to` sequence.
        pb.reset(PathStyle::Stroke(StrokeOptions {
            line_width: 1.5,
            ..Default::default()
        }));
        pb.move_to(pts[0]);
        for &p in &pts[1..] {
            pb.line_to(p);
        }
        pb.tessellate_into(&mut verts);
        let retained_ptr = pb
            .current
            .as_ref()
            .expect("retained current")
            .points
            .as_ptr();
        let retained_cap = pb.current.as_ref().unwrap().points.capacity();
        assert!(retained_cap >= 40);

        // Subsequent `reset` + `move_to` + `line_to` must reuse the exact same backing buffer.
        pb.reset(PathStyle::Stroke(StrokeOptions {
            line_width: 1.5,
            ..Default::default()
        }));
        pb.move_to(pts[0]);
        assert_eq!(pb.current.as_ref().unwrap().points.as_ptr(), retained_ptr);
        for &p in &pts[1..] {
            pb.line_to(p);
        }
        assert_eq!(pb.current.as_ref().unwrap().points.as_ptr(), retained_ptr);
        pb.tessellate_into(&mut verts);
        assert_eq!(pb.current.as_ref().unwrap().points.as_ptr(), retained_ptr);

        // Warm up `add_polygon` sequence, then verify subsequent calls reuse the retained buffer.
        pb.reset(PathStyle::Stroke(StrokeOptions {
            line_width: 1.5,
            ..Default::default()
        }));
        pb.add_polygon(&pts[..32], true);
        pb.tessellate_into(&mut verts);
        let poly_ptr = pb
            .current
            .as_ref()
            .expect("retained polygon buf")
            .points
            .as_ptr();
        let subpaths_ptr = pb.subpaths.as_ptr();

        pb.reset(PathStyle::Stroke(StrokeOptions {
            line_width: 1.5,
            ..Default::default()
        }));
        pb.add_polygon(&pts[..32], true);
        assert_eq!(pb.subpaths[0].points.as_ptr(), poly_ptr);
        assert_eq!(pb.subpaths.as_ptr(), subpaths_ptr);
        pb.tessellate_into(&mut verts);
        assert_eq!(pb.current.as_ref().unwrap().points.as_ptr(), poly_ptr);
    }
}
