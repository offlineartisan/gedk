//! Arrows between the views of an app: how people get from one to the next.

use gedk::prelude::*;

use crate::workbench::canvas::ScreenRect;

/// How far a line sits from the middle of a frame's side, so a pair of views that lead to each
/// other get two lines instead of one drawn twice.
const SHIFT: f32 = 14.;
const THICK: f32 = 1.5;
const HEAD: usize = 7;
const DASH: (f32, f32) = (6., 4.);

/// One arrow in canvas-local screen pixels.
#[derive(Clone, Debug, PartialEq)]
pub(super) struct Link {
    /// Right-angled corners from the side of one frame to the side of the other.
    points: [(f32, f32); 4],
    pub label: String,
    /// Where the label is centered.
    pub label_at: (f32, f32),
    /// The room the label has across.
    pub room: f32,
    /// Drawn dashed while either end is only planned.
    pub planned: bool,
}

impl Link {
    /// Routes an arrow through the gap between two frames, or returns `None` when they overlap
    /// and there is no gap.
    pub fn between(from: ScreenRect, to: ScreenRect, label: String, planned: bool) -> Option<Self> {
        let middle = |r: ScreenRect| (r.x + r.w * 0.5, r.y + r.h * 0.5);
        let ((fx, fy), (tx, ty)) = (middle(from), middle(to));
        let shift = SHIFT.min(from.h.min(to.h) * 0.25);
        let across = |x0: f32, x1: f32, off: f32| {
            let mid = (x0 + x1) * 0.5 + off * 0.5;
            let (y0, y1) = (fy + off, ty + off);
            (
                [(x0, y0), (mid, y0), (mid, y1), (x1, y1)],
                (mid, (y0 + y1) * 0.5),
                (x1 - x0).abs(),
            )
        };
        let down = |y0: f32, y1: f32, off: f32| {
            let mid = (y0 + y1) * 0.5 + off * 0.5;
            let (x0, x1) = (fx + off, tx + off);
            (
                [(x0, y0), (x0, mid), (x1, mid), (x1, y1)],
                ((x0 + x1) * 0.5, mid),
                from.w,
            )
        };
        let (points, label_at, room) = if to.x >= from.right() {
            across(from.right(), to.x, -shift)
        } else if to.right() <= from.x {
            across(from.x, to.right(), shift)
        } else if to.y >= from.bottom() {
            down(from.bottom(), to.y, -shift)
        } else if to.bottom() <= from.y {
            down(from.y, to.bottom(), shift)
        } else {
            return None;
        };
        Some(Self {
            points,
            label,
            label_at,
            room,
            planned,
        })
    }

    pub fn paint(&self, window: &mut Window, origin: Point<Pixels>, color: Rgba) {
        let mut quad = |x: f32, y: f32, w: f32, h: f32| {
            window.paint_quad(fill(
                Bounds::new(
                    point(origin.x + px(x), origin.y + px(y)),
                    Size::new(px(w), px(h)),
                ),
                color,
            ));
        };
        for pair in self.points.windows(2) {
            let ((x0, y0), (x1, y1)) = (pair[0], pair[1]);
            let length = (x1 - x0).abs() + (y1 - y0).abs();
            let level = y0 == y1;
            let (sx, sy) = (x0.min(x1), y0.min(y1));
            let mut at = 0.;
            while at < length {
                let run = if self.planned { DASH.0 } else { length }.min(length - at);
                if level {
                    quad(sx + at, sy - THICK * 0.5, run, THICK);
                } else {
                    quad(sx - THICK * 0.5, sy + at, THICK, run);
                }
                at += if self.planned { DASH.0 + DASH.1 } else { length };
            }
        }
        let [.., (px0, py0), (x, y)] = self.points;
        for i in 0..HEAD {
            // One-pixel slices that widen away from the tip.
            let (back, half) = (i as f32, (i as f32 + 1.) * 0.6);
            if (py0 - y).abs() < f32::EPSILON {
                let side = if px0 < x { x - back - 1. } else { x + back };
                quad(side, y - half, 1., half * 2.);
            } else {
                let side = if py0 < y { y - back - 1. } else { y + back };
                quad(x - half, side, half * 2., 1.);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn frame(x: f32, y: f32) -> ScreenRect {
        ScreenRect {
            x,
            y,
            w: 200.,
            h: 150.,
        }
    }

    #[test]
    fn arrows_start_and_end_on_the_facing_sides() {
        let (a, right, below) = (frame(0., 0.), frame(280., 0.), frame(0., 210.));
        let link = |from, to| Link::between(from, to, String::new(), false).unwrap();
        let go = link(a, right);
        assert_eq!((go.points[0].0, go.points[3].0), (200., 280.));
        let back = link(right, a);
        assert_eq!((back.points[0].0, back.points[3].0), (280., 200.));
        assert_ne!(go.points[0].1, back.points[0].1, "two lines, not one");
        let down = link(a, below);
        assert_eq!((down.points[0].1, down.points[3].1), (150., 210.));
        assert!(Link::between(a, frame(50., 50.), String::new(), false).is_none());
    }
}
