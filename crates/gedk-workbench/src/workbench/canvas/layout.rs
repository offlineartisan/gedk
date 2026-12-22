//! Geometry shared by the selection toolbar and canvas menus.
use super::{CanvasRect, SLOT_GAP};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Arrange {
    Left,
    Center,
    Right,
    Top,
    Middle,
    Bottom,
    Horizontal,
    Vertical,
    Grid,
}

impl Arrange {
    pub fn minimum(self) -> usize {
        match self {
            Self::Horizontal | Self::Vertical => 3,
            _ => 2,
        }
    }

    /// Return positions in input order. Distribution uses equal clear space between
    /// frames, including when presets differ. A crowded row expands to avoid overlap.
    pub fn positions(self, rects: &[CanvasRect]) -> Vec<(f32, f32)> {
        use Arrange::*;
        let mut out: Vec<_> = rects.iter().map(|r| (r.x, r.y)).collect();
        if rects.len() < self.minimum() {
            return out;
        }
        let left = rects.iter().map(|r| r.x).reduce(f32::min).unwrap();
        let top = rects.iter().map(|r| r.y).reduce(f32::min).unwrap();
        let right = rects.iter().map(|r| r.right()).reduce(f32::max).unwrap();
        let bottom = rects.iter().map(|r| r.bottom()).reduce(f32::max).unwrap();
        let mut order: Vec<_> = (0..rects.len()).collect();
        match self {
            Grid => {
                let cols = (rects.len() as f32).sqrt().ceil() as usize;
                order.sort_by(|&a, &b| {
                    rects[a]
                        .y
                        .total_cmp(&rects[b].y)
                        .then(rects[a].x.total_cmp(&rects[b].x))
                });
                let mut widths = vec![0f32; cols];
                for row in order.chunks_mut(cols) {
                    row.sort_by(|&a, &b| rects[a].x.total_cmp(&rects[b].x));
                    for (i, &k) in row.iter().enumerate() {
                        widths[i] = widths[i].max(rects[k].w);
                    }
                }
                let mut y = top;
                for row in order.chunks(cols) {
                    let mut x = left;
                    let mut height = 0f32;
                    for (i, &k) in row.iter().enumerate() {
                        out[k] = (x, y);
                        x += widths[i] + SLOT_GAP;
                        height = height.max(rects[k].h);
                    }
                    y += height + SLOT_GAP;
                }
            }
            Horizontal | Vertical => {
                let horizontal = self == Horizontal;
                let axis = |r: CanvasRect| if horizontal { (r.x, r.w) } else { (r.y, r.h) };
                order.sort_by(|&a, &b| axis(rects[a]).0.total_cmp(&axis(rects[b]).0));
                let (mut pos, end) = if horizontal {
                    (left, right)
                } else {
                    (top, bottom)
                };
                let occupied: f32 = rects.iter().map(|&r| axis(r).1).sum();
                let gap = ((end - pos - occupied) / (rects.len() - 1) as f32).max(0.);
                for k in order {
                    if horizontal {
                        out[k].0 = pos;
                    } else {
                        out[k].1 = pos;
                    }
                    pos += axis(rects[k]).1 + gap;
                }
            }
            _ => {
                for (pt, r) in out.iter_mut().zip(rects) {
                    match self {
                        Left => pt.0 = left,
                        Center => pt.0 = (left + right - r.w) * 0.5,
                        Right => pt.0 = right - r.w,
                        Top => pt.1 = top,
                        Middle => pt.1 = (top + bottom - r.h) * 0.5,
                        Bottom => pt.1 = bottom - r.h,
                        _ => unreachable!(),
                    }
                }
            }
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::{Arrange::*, *};
    #[test]
    fn mixed_presets_align_distribute_and_tidy_in_spatial_order() {
        let r = [
            CanvasRect {
                x: 120.,
                y: 200.,
                w: 30.,
                h: 20.,
            },
            CanvasRect {
                x: 0.,
                y: 0.,
                w: 40.,
                h: 60.,
            },
            CanvasRect {
                x: 65.,
                y: 70.,
                w: 20.,
                h: 30.,
            },
        ];
        for action in [Left, Center, Right, Top, Middle, Bottom] {
            for ((x, y), f) in action.positions(&r).into_iter().zip(r) {
                match action {
                    Left => assert_eq!(x, 0.),
                    Center => assert_eq!(x + f.w / 2., 75.),
                    Right => assert_eq!(x + f.w, 150.),
                    Top => assert_eq!(y, 0.),
                    Middle => assert_eq!(y + f.h / 2., 110.),
                    Bottom => assert_eq!(y + f.h, 220.),
                    _ => unreachable!(),
                }
            }
        }
        assert_eq!(Horizontal.positions(&r)[2], (70., 70.));
        assert_eq!(Vertical.positions(&r)[2], (65., 115.));
        assert_eq!(Grid.positions(&r), [(0., 108.), (0., 0.), (88., 0.)]);
    }
}
