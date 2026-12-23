//! Indeterminate work. Use [`super::progress_indicator`] for a measured fraction.
//! Every glyph paints into one fixed slot. A window shares one clock across all
//! visible slots, including placeholders, regardless of how many rows come and go.

use crate::prelude::*;
use crate::{Corners, Edges};
use gedk_platform::AccessibilityRole;
use std::f32::consts::TAU;
use std::time::Duration;

fn visible(window: &Window, bounds: Bounds<Pixels>) -> bool {
    let mask = Bounds::from_rect(window.scene().current_content_mask().bounds);
    let viewport = Bounds::new(point(px(0.), px(0.)), window.viewport_size());
    !bounds.intersect(mask).intersect(viewport).is_empty()
}

const DEFAULT_PERIOD: Duration = Duration::from_millis(1200);

fn cycle(window: &mut Window, period: Duration) -> f32 {
    const CLOCK: u64 = u64::from_be_bytes(*b"activity");
    window.request_animation_frame();
    (window.animation_elapsed(CLOCK).as_secs_f64() / period.as_secs_f64()).fract() as f32
}

/// Named, busy progress indicator. Remove it when work stops or needs user input.
pub fn activity_indicator(id: impl Into<ElementId>, label: impl Into<String>) -> ActivityIndicator {
    ActivityIndicator {
        id: id.into(),
        label: label.into(),
        pattern: ActivityPattern::Ring,
        side: px(18.),
        color: None,
        period: DEFAULT_PERIOD,
        phase: None,
    }
}

/// A theme-aware indeterminate indicator. It has no numeric accessibility value.
pub struct ActivityIndicator {
    id: ElementId,
    label: String,
    pattern: ActivityPattern,
    side: Pixels,
    color: Option<Rgba>,
    period: Duration,
    phase: Option<f32>,
}

impl ActivityIndicator {
    pub fn pattern(mut self, pattern: ActivityPattern) -> Self {
        self.pattern = pattern;
        self
    }

    pub fn size(mut self, side: Pixels) -> Self {
        self.side = px(side.0.max(8.));
        self
    }

    pub fn color(mut self, color: Rgba) -> Self {
        self.color = Some(color);
        self
    }

    /// Duration of one loop, bounded to at least 400 ms.
    pub fn period(mut self, period: Duration) -> Self {
        self.period = period.max(Duration::from_millis(400));
        self
    }

    /// Freeze at a fraction of the loop for rehearsal. Reduced motion takes precedence.
    pub fn phase(mut self, phase: f32) -> Self {
        self.phase = Some(phase);
        self
    }
}

impl IntoElement for ActivityIndicator {
    type Element = Component<Self>;
    fn into_element(self) -> Self::Element {
        Component::new(self)
    }
}

impl RenderOnce for ActivityIndicator {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let color = self.color.unwrap_or_else(|| window.theme(cx).accent);
        div()
            .id(self.id)
            .w(self.side)
            .h(self.side)
            .flex_shrink_0()
            .a11y_role(AccessibilityRole::ProgressIndicator)
            .a11y_name(self.label)
            .a11y_busy(true)
            .a11y_value("In progress")
            .child(
                self.pattern
                    .glyph(color, self.period, self.phase)
                    .size_full(),
            )
    }
}

/// A coherent sweep across a group of placeholder shapes. Sample once per
/// canvas, then paint every line, avatar or instrument part with the same brush.
#[derive(Clone, Copy, Default)]
pub struct Shimmer {
    band: Option<(f32, f32)>,
}

impl Shimmer {
    /// A still brush is also available as `Shimmer::default()` for cached previews.
    pub fn new(window: &mut Window, bounds: Bounds<Pixels>) -> Self {
        if window.prefers_reduced_motion() || !visible(window, bounds) {
            return Self::default();
        }
        let phase = cycle(window, Duration::from_millis(1800));
        let width = bounds.size.width.0;
        let radius = width * 0.28;
        let x = bounds.origin.x.0 - radius + phase * (width + 2. * radius);
        Self {
            // Two masks meet at the peak. Align their shared edge to a physical
            // pixel so the software rasterizer never composites a column twice.
            band: Some((
                (x * window.scale_factor()).round() / window.scale_factor(),
                radius,
            )),
        }
    }

    /// Paint a placeholder with the supplied resting ink. Use translucent ink
    /// over the actual panel so the highlight works on either theme.
    pub fn paint(self, window: &mut Window, bounds: Bounds<Pixels>, radius: Pixels, ink: Rgba) {
        if bounds.is_empty() {
            return;
        }
        let corners = Corners::all(radius);
        let mut block = fill(bounds, ink);
        block.corner_radii = corners;
        window.paint_quad(block);
        let Some((center, reach)) = self.band else {
            return;
        };
        let w = bounds.size.width.0;
        let peak = (center - bounds.origin.x.0) / w;
        let span = reach / w;
        // One two-stop gradient on each side of the peak. Clip the gradient,
        // keeping the original rounded silhouette even at the leading edge.
        for (from, to, rising) in [(peak - span, peak, true), (peak, peak + span, false)] {
            let a = from.max(0.);
            let b = to.min(1.);
            if b <= a {
                continue;
            }
            let stop = |t: f32| {
                let amount = if rising { t - from } else { to - t };
                linear_color_stop(ink.opacity(0.75 * amount / span), t)
            };
            let gradient = linear_gradient(90., stop(a), stop(b));
            let start = if rising { bounds.left().0 } else { center };
            let end = if rising { center } else { bounds.right().0 };
            let mask = Bounds::from_xywh(start, bounds.top().0, end - start, bounds.size.height.0);
            window.with_content_mask(mask, |win| {
                win.scene_mut().insert_quad_ex(
                    bounds.to_rect(),
                    gradient.to_scene(1.),
                    [0.; 4],
                    corners.to_scene(),
                    Edges::ZERO.to_scene(),
                    BorderStyle::Solid.to_scene(),
                );
            });
        }
    }
}

/// A decorative loading slot. Group placeholders under a single named busy
/// region. Give the slot the final content's dimensions to avoid layout shifts.
pub fn skeleton(width: Pixels, height: Pixels) -> Canvas {
    canvas(move |bounds, window, cx| {
        let theme = window.theme(cx);
        let ink = theme
            .text
            .opacity(if theme.high_contrast { 0.32 } else { 0.14 });
        Shimmer::new(window, bounds).paint(window, bounds, px(3.), ink);
    })
    .w(width)
    .h(height)
    .flex_shrink_0()
}

/// Native activity glyphs. All geometry is expressed in a centred 24-unit box.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ActivityPattern {
    Ring,
    Sweep,
    Dual,
    Orbit,
    Rays,
    Dial,
    Dots,
    Bounce,
    Pulse,
    Ripple,
    Echo,
    Chase,
    Bars,
    Wave,
    Levels,
    Helix,
    Stream,
    Cradle,
    Grid,
    Tiles,
    Fold,
    Shuffle,
    Triangle,
    Jelly,
    Infinity,
    Spiral,
    Signal,
    Heart,
    Trace,
    Pendulum,
    Slide,
    Fusion,
    Flip,
    Pinwheel,
    Hourglass,
    Eclipse,
}

struct Glyph<'a> {
    win: &'a mut Window,
    center: Point<Pixels>,
    unit: f32,
    ink: Rgba,
}

impl Glyph<'_> {
    fn at(&self, x: f32, y: f32) -> Point<Pixels> {
        point(
            self.center.x + px(x * self.unit),
            self.center.y + px(y * self.unit),
        )
    }

    fn block(&mut self, x: f32, y: f32, w: f32, h: f32, r: f32, alpha: f32) {
        let rect = Bounds::new(
            self.at(x - w / 2., y - h / 2.),
            size(px(w * self.unit), px(h * self.unit)),
        );
        let mut q = fill(rect, self.ink.opacity(alpha));
        q.corner_radii = Corners::all(px(r * self.unit));
        self.win.paint_quad(q);
    }

    fn dot(&mut self, x: f32, y: f32, radius: f32, alpha: f32) {
        self.block(x, y, radius * 2., radius * 2., radius, alpha);
    }

    fn stroke(&self, width: f32) -> PathBuilder {
        PathBuilder::stroke(px(width * self.unit)).with_style(PathStyle::Stroke(StrokeOptions {
            line_width: (width * self.unit).max(1.),
            line_cap: LineCap::Round,
            line_join: LineJoin::Round,
            ..Default::default()
        }))
    }

    fn arc(&mut self, y: f32, radius: f32, start: f32, turns: f32, width: f32, alpha: f32) {
        let mut path = self.stroke(width);
        path.arc(
            self.at(0., y),
            px(radius * self.unit),
            start * TAU,
            (start + turns) * TAU,
        );
        self.win
            .paint_path_builder(&mut path, self.ink.opacity(alpha));
    }

    fn line(&mut self, points: &[(f32, f32)], width: f32, alpha: f32) {
        let mut path = self.stroke(width);
        path.move_to(self.at(points[0].0, points[0].1));
        for &(x, y) in &points[1..] {
            path.line_to(self.at(x, y));
        }
        self.win
            .paint_path_builder(&mut path, self.ink.opacity(alpha));
    }
}

fn wave(t: f32) -> f32 {
    0.5 - 0.5 * (TAU * t).cos()
}

impl ActivityPattern {
    /// A decorative glyph beside an existing accessible status. The status owns
    /// the name and busy semantics. Use [`activity_indicator`] for standalone use.
    pub fn decoration(self, side: Pixels, color: Rgba) -> Canvas {
        self.glyph(color, DEFAULT_PERIOD, None)
            .w(side)
            .h(side)
            .flex_shrink_0()
    }

    fn glyph(self, color: Rgba, period: Duration, sample: Option<f32>) -> Canvas {
        canvas(move |bounds, window, _| {
            if !visible(window, bounds) {
                return;
            }
            let phase = if window.prefers_reduced_motion() {
                // Keep the rotating plane broadside in the still frame.
                if self == Self::Flip { 0.1 } else { 0.25 }
            } else {
                sample.unwrap_or_else(|| cycle(window, period))
            };
            self.paint(window, bounds, color, phase);
        })
    }

    /// Draw one sample without scheduling frames. `phase` wraps every turn.
    pub fn paint(self, window: &mut Window, bounds: Bounds<Pixels>, ink: Rgba, phase: f32) {
        if bounds.is_empty() {
            return;
        }
        let t = if phase.is_finite() {
            // A tiny negative phase can round up to exactly one.
            phase.rem_euclid(1.).fract()
        } else {
            0.
        };
        let (w, h) = (bounds.size.width.0, bounds.size.height.0);
        let mut g = Glyph {
            win: window,
            center: point(bounds.origin.x + px(w / 2.), bounds.origin.y + px(h / 2.)),
            unit: w.min(h) / 24.,
            ink,
        };
        use ActivityPattern::*;
        match self {
            Ring | Sweep | Dual | Orbit => {
                let start = t - 0.25;
                g.arc(0., 9., 0., 1., 2.3, 0.16);
                match self {
                    Ring => g.arc(0., 9., start, 0.68, 2.4, 1.),
                    Sweep => g.arc(0., 9., start, 0.1 + 0.68 * wave(t), 2.4, 1.),
                    Dual => {
                        g.arc(0., 9., start, 0.41, 2.3, 1.);
                        g.arc(0., 5., -start, 0.59, 2.3, 0.78);
                    }
                    _ => {
                        let (y, x) = (start * TAU).sin_cos();
                        g.dot(9. * x, 9. * y, 2.2, 1.);
                        g.dot(0., 0., 2.5 + wave(t), 0.7);
                    }
                }
            }
            Rays | Chase => {
                for i in 0..12 {
                    let u = i as f32 / 12.;
                    let strength = 1. - (t - u).rem_euclid(1.);
                    let (y, x) = (TAU * (u - 0.25)).sin_cos();
                    if self == Rays {
                        g.line(
                            &[(6. * x, 6. * y), (10. * x, 10. * y)],
                            2.,
                            0.16 + 0.84 * strength,
                        );
                    } else {
                        g.dot(
                            9. * x,
                            9. * y,
                            0.7 + 1.35 * strength,
                            0.24 + 0.76 * strength,
                        );
                    }
                }
            }
            Dial => {
                g.arc(0., 9.5, 0., 1., 1.6, 0.55);
                let (x, y) = (TAU * t).sin_cos();
                g.line(&[(-3., -2.), (0., 0.), (6. * x, -6. * y)], 1.8, 1.);
            }
            Dots | Bounce => {
                for i in -1..=1 {
                    let x = i as f32;
                    let a = wave(t - x * 0.17);
                    if self == Dots {
                        g.dot(x * 7., 0., 1.65 + 1.2 * a, 0.35 + 0.65 * a);
                    } else {
                        g.dot(x * 7., 3. - 8. * a.powi(3), 2.6, 1.);
                    }
                }
            }
            Pulse => {
                g.dot(0., 0., 6. + 4.5 * wave(t), 0.24);
                g.dot(0., 0., 5.5 - 2.5 * wave(t), 1.);
            }
            Ripple | Echo => {
                for offset in [0., 0.5] {
                    let age = (t + offset).fract();
                    let r = 1. + 9.5 * age;
                    let attack = (age * 12.).min(1.);
                    if self == Ripple {
                        g.arc(0., r, 0., 1., 1.8, attack * (1. - age).sqrt());
                    } else {
                        g.dot(0., 0., r, 0.8 * attack * (1. - age));
                    }
                }
            }
            Bars | Wave | Levels => {
                for i in -2..=2 {
                    let x = i as f32;
                    let a = wave(t - x * 0.14);
                    let h = match self {
                        Bars => 14.,
                        Wave => 4. + 15. * a * a,
                        _ => 3. + (16. - 4. * x.abs()) * wave(t * (x.abs() + 1.) + x * 0.28),
                    };
                    g.block(
                        x * 4.2,
                        if self == Levels { 9. - h / 2. } else { 0. },
                        2.8,
                        h,
                        1.4,
                        if self == Bars { 0.18 + 0.82 * a } else { 1. },
                    );
                }
            }
            Helix => {
                for i in -3..=3 {
                    let x = i as f32;
                    let (y, z) = (TAU * (t - x * 0.12)).sin_cos();
                    for sign in [-1., 1.] {
                        g.dot(
                            3.15 * x,
                            5. * y * sign,
                            1.42 + 0.26 * z * sign,
                            0.68 + 0.32 * z * sign,
                        );
                    }
                }
            }
            Stream => {
                for i in 0..4 {
                    let u = (t + i as f32) / 4.;
                    g.dot(20. * u - 10., 0., 2.4 * (u * TAU / 2.).sin(), 1.);
                }
            }
            Cradle => {
                let swing = (TAU * t).sin();
                for i in -2..=2 {
                    let x = i as f32;
                    let shift = (swing * x / 2.).max(0.).powi(2) * (x.abs() - 1.).max(0.);
                    g.dot(x * (3.2 + 1.65 * shift), 1. - 4. * shift, 1.55, 1.);
                }
            }
            Grid | Tiles => {
                for i in 0..9 {
                    let x = (i % 3) as f32 - 1.;
                    let y = (i / 3) as f32 - 1.;
                    let a = wave(t - (x + y) * 0.13);
                    if self == Grid {
                        g.dot(x * 7., y * 7., 1.3 + 1.7 * a, 0.32 + 0.68 * a);
                    } else {
                        let side = 2. + 4.25 * a;
                        g.block(x * 7., y * 7., side, side, 0.65, 1.);
                    }
                }
            }
            Fold | Shuffle => {
                let corners = [(-5., -5.), (5., -5.), (5., 5.), (-5., 5.)];
                // The vacant corner travels clockwise as one tile at a time slides into it.
                let turn = t * 4.;
                let vacant = turn.floor() as usize;
                for (i, &(x, y)) in corners.iter().enumerate() {
                    if self == Fold {
                        let f = wave(t - i as f32 / 4.);
                        g.block(x, y, 1. + 8. * f, 9., 0.7, 0.4 + 0.6 * f);
                    } else if i != vacant {
                        let (dx, dy) = corners[vacant];
                        let k = if i == (vacant + 1) % 4 {
                            wave(turn.fract() / 2.)
                        } else {
                            0.
                        };
                        g.block(x + (dx - x) * k, y + (dy - y) * k, 7.5, 7.5, 1.4, 1.);
                    }
                }
            }
            Triangle => {
                let vertices = [(0., -8.), (8., 6.), (-8., 6.)];
                for (i, &(x, y)) in vertices.iter().enumerate() {
                    let (dx, dy) = vertices[(i + 1) % 3];
                    let k = wave(t / 2.);
                    g.dot(x + (dx - x) * k, y + (dy - y) * k, 2.7, 1.);
                }
            }
            Jelly => {
                let lift = wave(t);
                let squash = (1. - lift).powi(5);
                g.block(0., 9.5, 13. - 7. * lift, 1.4, 0.7, 0.35 - 0.22 * lift);
                g.block(
                    0.,
                    3. - 9. * lift + 2. * squash,
                    10. + 6. * squash,
                    10. - 4. * squash,
                    3.,
                    1.,
                );
            }
            Infinity | Spiral => {
                if self == Infinity {
                    let points = std::array::from_fn::<_, 41, _>(|i| {
                        let a = TAU * i as f32 / 40.;
                        (9. * a.sin(), 4.6 * (2. * a).sin())
                    });
                    g.line(&points, 1.55, 0.28);
                }
                for i in (0..18).rev() {
                    let u = i as f32 / 18.;
                    let a = TAU * (t - 0.41 * u);
                    let (x, y) = if self == Infinity {
                        (9. * a.sin(), 4.6 * (2. * a).sin())
                    } else {
                        let r = 9. - 7. * u;
                        (r * (a * 3.).cos(), r * (a * 3.).sin())
                    };
                    g.dot(x, y, 2. - 1.3 * u, 1. - 0.8 * u);
                }
            }
            Signal => {
                g.dot(0., 6., 1.8, 1.);
                for i in 1..=3 {
                    let k = i as f32;
                    g.arc(
                        6.,
                        k * 4.5,
                        0.635,
                        0.23,
                        2.1,
                        0.18 + 0.82 * wave(t - k * 0.16),
                    );
                }
            }
            Heart => {
                let s = 0.78 + 0.22 * wave(t).powi(3);
                let mut path = PathBuilder::fill();
                path.move_to(g.at(0., 10. * s));
                path.cubic_bezier_to(
                    g.at(0., -4. * s),
                    g.at(-18. * s, -3. * s),
                    g.at(-8. * s, -14. * s),
                );
                path.cubic_bezier_to(
                    g.at(0., 10. * s),
                    g.at(8. * s, -14. * s),
                    g.at(18. * s, -3. * s),
                );
                path.close();
                g.win.paint_path_builder(&mut path, ink);
            }
            Trace => {
                let path = [
                    (-10., 0.),
                    (-6., 0.),
                    (-3., -6.),
                    (1., 8.),
                    (5., -2.),
                    (7., 0.),
                    (10., 0.),
                ];
                g.line(&path, 1.6, 0.42);
                let u = wave(t) * 6.;
                let i = (u.floor() as usize).min(5);
                let (x, y) = path[i];
                let (dx, dy) = path[i + 1];
                g.dot(
                    x + (dx - x) * (u - i as f32),
                    y + (dy - y) * (u - i as f32),
                    1.9,
                    1.,
                );
            }
            Slide => {
                let left = -10. + 14. * wave(t - 0.05);
                let right = -4. + 14. * wave(t + 0.05);
                g.block(0., 0., 22., 2.4, 1.2, 0.18);
                g.block((left + right) / 2., 0., right - left, 2.4, 1.2, 1.);
            }
            Fusion => {
                let d = 7. * wave(t);
                let r = 5. - 0.17 * d;
                // A narrowing curved neck joins the two drops until they split.
                if d < 6. {
                    let neck = (6. - d).min(r);
                    let mut bridge = PathBuilder::fill();
                    bridge.move_to(g.at(-d, -r));
                    bridge.curve_to(g.at(d, -r), g.at(0., r - 2. * neck));
                    bridge.line_to(g.at(d, r));
                    bridge.curve_to(g.at(-d, r), g.at(0., 2. * neck - r));
                    bridge.close();
                    g.win.paint_path_builder(&mut bridge, ink);
                }
                g.dot(-d, 0., r, 1.);
                g.dot(d, 0., r, 1.);
            }
            Flip => {
                // Project a square rotating around its vertical centre line.
                let (sin, cos) = (t * TAU).sin_cos();
                let mut face = PathBuilder::fill();
                for (i, (x, y)) in [(-7., -7.), (7., -7.), (7., 7.), (-7., 7.)]
                    .into_iter()
                    .enumerate()
                {
                    let perspective = 32. / (32. + x * sin);
                    let pt = g.at(x * cos.abs().max(0.12) * perspective, y * perspective);
                    if i == 0 {
                        face.move_to(pt);
                    } else {
                        face.line_to(pt);
                    }
                }
                face.close();
                g.win
                    .paint_path_builder(&mut face, ink.opacity(0.76 + 0.24 * cos));
            }
            Pinwheel => {
                for i in 0..5 {
                    let a = TAU * (t + i as f32 / 5.);
                    let (y, x) = a.sin_cos();
                    let (v, u) = (a + 0.82).sin_cos();
                    let mut blade = PathBuilder::fill();
                    blade.move_to(g.at(x, y));
                    blade.line_to(g.at(10. * x, 10. * y));
                    blade.curve_to(g.at(u, v), g.at(11. * u, 11. * v));
                    blade.close();
                    g.win
                        .paint_path_builder(&mut blade, ink.opacity(1. - 0.14 * i as f32));
                }
            }
            Hourglass => {
                let (y, x) = (TAU * wave(t / 2.) / 2.).sin_cos();
                for s in [-1., 1.] {
                    let mut bulb = PathBuilder::fill();
                    bulb.move_to(g.at(0., 0.));
                    bulb.line_to(g.at(s * (6. * x - 8. * y), s * (6. * y + 8. * x)));
                    bulb.line_to(g.at(s * (-6. * x - 8. * y), s * (-6. * y + 8. * x)));
                    bulb.close();
                    g.win.paint_path_builder(
                        &mut bulb,
                        ink.opacity(0.7 - 0.3 * s * (TAU * t / 2.).cos()),
                    );
                }
            }
            Eclipse => {
                // A revolving crescent bounded by two quadratic arcs.
                let (y, x) = (TAU * t).sin_cos();
                let mut moon = PathBuilder::fill();
                moon.move_to(g.at(-10. * x, -10. * y));
                moon.curve_to(g.at(10. * x, 10. * y), g.at(-19. * y, 19. * x));
                moon.curve_to(g.at(-10. * x, -10. * y), g.at(-6. * y, 6. * x));
                moon.close();
                g.win.paint_path_builder(&mut moon, ink);
                g.dot(4. * y, -4. * x, 2.4, 0.62);
            }
            Pendulum => {
                let a = (TAU * t).cos() * 0.7;
                let (x, y) = (12. * a.sin(), 12. * a.cos() - 6.);
                g.line(&[(0., -6.), (x, y)], 1.9, 1.);
                g.dot(0., -6., 2., 0.58);
                g.dot(x, y, 3., 1.);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testing::TestApp;
    use gedk_platform::AccessibilityPreferences;

    #[derive(Default)]
    struct Wait {
        done: bool,
        clipped: bool,
        frozen: bool,
    }

    impl Render for Wait {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            let mut slot = div().w(px(100.)).h(px(32.)).flex().items_center();
            if self.done {
                slot = slot.child("Saved");
            } else {
                let indicator = activity_indicator("sync", "Syncing").size(px(16.));
                slot = if self.frozen {
                    slot.child(indicator.phase(0.5))
                } else {
                    slot.child(indicator).child(skeleton(px(64.), px(12.)))
                };
            }
            div()
                .size_full()
                .overflow_hidden()
                .child(
                    slot.absolute()
                        .left(px(if self.clipped { 220. } else { 0. })),
                )
        }
    }

    #[test]
    fn only_visible_live_work_requests_frames() {
        let mut view = TestApp::open_window(200., 60., |app| app.new_entity(|_| Wait::default()));
        let busy = view.find_by_name("Syncing").unwrap();
        assert_eq!(busy.role, AccessibilityRole::ProgressIndicator);
        assert!(busy.busy && busy.numeric_value.is_none());
        assert!(view.window().has_pending_animation_frame());
        view.set_accessibility_preferences(AccessibilityPreferences {
            reduce_motion: Some(true),
            ..Default::default()
        });
        assert!(!view.window().has_pending_animation_frame());
        assert_eq!(view.find_by_name("Syncing").unwrap().bounds, busy.bounds);
        view.set_accessibility_preferences(AccessibilityPreferences::default());
        assert!(view.window().has_pending_animation_frame());
        for (clipped, frozen, done, running) in [
            (true, false, false, false),
            (false, true, false, false),
            (false, false, false, true),
            (false, false, true, false),
        ] {
            view.update_root(|state, cx| {
                *state = Wait {
                    clipped,
                    frozen,
                    done,
                };
                cx.notify();
            });
            assert_eq!(view.window().has_pending_animation_frame(), running);
        }
        assert!(view.find_by_name("Syncing").is_none());
        view.assert_has_text("Saved");
    }

    #[cfg(feature = "renderer-software")]
    #[test]
    fn shimmer_has_one_smooth_peak_at_fractional_scale() {
        use crate::software::SoftwareRunner;

        struct Strip;
        impl Render for Strip {
            fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
                canvas(|bounds, window, _| {
                    Shimmer::new(window, bounds).paint(
                        window,
                        bounds,
                        px(0.),
                        white().opacity(0.2),
                    );
                })
                .size_full()
            }
        }

        for scale in [1., 1.25, 2.] {
            let mut runner =
                SoftwareRunner::new((200, 20), scale, |app| app.new_entity(|_| Strip)).unwrap();
            runner
                .window
                .advance_animation_clock(Duration::from_secs(60));
            let black = [0., 0., 0., 1.];
            runner.frame(black).unwrap();
            runner
                .window
                .advance_animation_clock(Duration::from_millis(817));
            runner.frame(black).unwrap();
            let row: Vec<_> = runner
                .pixels()
                .chunks_exact(4)
                .skip(2000)
                .take(200)
                .map(|p| p[0])
                .collect();
            assert!(row.iter().max().unwrap() - row.iter().min().unwrap() > 20);
            assert!(
                row.windows(2).all(|p| p[0].abs_diff(p[1]) <= 2),
                "seam at {scale}x"
            );
        }
    }
}
