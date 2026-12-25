//! Draws a table as a landscape. The projection is orthographic, so every frame has the same
//! size and distances along the table can be read off.

use super::style::{WavetableStyle, WavetableTrace, blend};
use super::table::{Cycle, POINTS};
use crate::color::Rgba;
use crate::geometry::{Bounds, Pixels, Point, point, px};
use crate::path::{LineCap, LineJoin, PathBuilder, PathStyle, StrokeOptions};
use crate::window::Window;
use gedk_platform::Rect;

/// The angles the table is seen from, in radians.
#[derive(Clone, Copy)]
pub(super) struct Camera {
    pub yaw: f32,
    pub pitch: f32,
}

pub(super) struct Scene<'a> {
    pub rows: &'a [Cycle],
    /// The frame that sounds, and where in the table it is.
    pub hot: &'a Cycle,
    pub hot_at: f32,
    /// The frame the control is set to, when another one sounds.
    pub set: Option<(&'a Cycle, f32)>,
    /// The level that the lit row is shaded to.
    pub ground: f32,
    /// Rows in front of this are not used, and dimmed.
    pub used: f32,
}

/// Maps the box of the table to the screen: phase and table position 0 to 1, level -1 to 1.
struct Projection {
    origin: [f32; 2],
    phase: [f32; 2],
    table: [f32; 2],
    height: f32,
}

impl Projection {
    /// The largest box that fits, seen from `camera`. A flat display turns the box to the front.
    fn fit(bounds: Bounds<Pixels>, camera: Camera) -> Self {
        let (w, h) = (bounds.size.width.0, bounds.size.height.0);
        let (sin_pitch, cos_pitch) = camera.pitch.clamp(0.17, 1.05).sin_cos();
        // Depth of the floor before it is foreshortened. It takes half of the height.
        let q = (0.5 * h / sin_pitch).min(w);
        let yaw = camera.yaw.clamp(0.0, 0.7).tan().min(0.36 * q / w).atan();
        let (sin, cos) = yaw.sin_cos();
        let cos2 = cos * cos - sin * sin;
        let width = (w * cos - q * sin) / cos2;
        let depth = (q * cos - w * sin) / cos2;
        let floor = q * sin_pitch;
        let height = (h - floor).min(0.6 * width * cos_pitch);
        let spare = h - floor - height;
        Self {
            origin: [
                bounds.origin.x.0,
                bounds.origin.y.0 + h - spare / 2.0 - width * sin * sin_pitch,
            ],
            phase: [width * cos, width * sin * sin_pitch],
            table: [depth * sin, -depth * cos * sin_pitch],
            height,
        }
    }

    fn at(&self, phase: f32, level: f32, table: f32) -> Point<Pixels> {
        point(
            px(self.origin[0] + phase * self.phase[0] + table * self.table[0]),
            px(
                self.origin[1] + phase * self.phase[1] + table * self.table[1]
                    - (level + 1.0) * 0.5 * self.height,
            ),
        )
    }

    fn along<'a>(
        &'a self,
        cycle: &'a Cycle,
        table: f32,
    ) -> impl DoubleEndedIterator<Item = Point<Pixels>> + 'a {
        cycle
            .iter()
            .enumerate()
            .map(move |(i, y)| self.at(i as f32 / (POINTS - 1) as f32, *y, table))
    }

    /// Draws every `n`th row, so that rows stay `apart` pixels apart. The last row is kept.
    fn stride(&self, rows: usize, apart: f32) -> usize {
        let gaps = rows.saturating_sub(1).max(1);
        let spacing = -self.table[1] / gaps as f32;
        (1..=gaps)
            .find(|n| gaps.is_multiple_of(*n) && *n as f32 * spacing >= apart)
            .unwrap_or(gaps)
    }
}

pub(super) fn paint(
    window: &mut Window,
    bounds: Bounds<Pixels>,
    camera: Camera,
    style: &WavetableStyle,
    scene: &Scene,
) {
    if bounds.size.width.0 < 8.0 || bounds.size.height.0 < 8.0 {
        return;
    }
    let view = Projection::fit(bounds, camera);
    match style.trace {
        WavetableTrace::Line => lines(window, &view, style, scene),
        WavetableTrace::Dots => dots(window, bounds, &view, style, scene),
    }
}

fn stroke(
    window: &mut Window,
    points: impl IntoIterator<Item = Point<Pixels>>,
    width: f32,
    color: Rgba,
) {
    let mut path = PathBuilder::stroke(px(width)).with_style(PathStyle::Stroke(StrokeOptions {
        line_width: width,
        line_cap: LineCap::Round,
        line_join: LineJoin::Round,
        ..Default::default()
    }));
    trace(&mut path, points);
    window.paint_path_builder(&mut path, color);
}

fn area(window: &mut Window, points: impl IntoIterator<Item = Point<Pixels>>, color: Rgba) {
    let mut path = PathBuilder::fill();
    trace(&mut path, points);
    path.close();
    window.paint_path_builder(&mut path, color);
}

fn trace(path: &mut PathBuilder, points: impl IntoIterator<Item = Point<Pixels>>) {
    for (i, p) in points.into_iter().enumerate() {
        if i == 0 {
            path.move_to(p);
        } else {
            path.line_to(p);
        }
    }
}

/// The areas between a row and `ground`, one per run on the same side of it. Together they would
/// cross themselves, and a path is filled correctly only when it does not.
fn lobes(row: &Cycle, ground: f32) -> Vec<Vec<(f32, f32)>> {
    let step = 1.0 / (POINTS - 1) as f32;
    let mut out = Vec::new();
    let mut lobe = vec![(0.0, ground), (0.0, row[0])];
    for i in 1..POINTS {
        let (from, to) = (row[i - 1] - ground, row[i] - ground);
        let x = i as f32 * step;
        if from * to < 0.0 {
            let x = (i as f32 - 1.0 + from / (from - to)) * step;
            lobe.push((x, ground));
            out.push(std::mem::replace(&mut lobe, vec![(x, ground)]));
        } else if from == 0.0 && to == 0.0 {
            // Nothing to fill along the ground.
            out.push(std::mem::replace(&mut lobe, vec![(x, ground)]));
            continue;
        }
        lobe.push((x, row[i]));
    }
    lobe.push((1.0, ground));
    out.push(lobe);
    out.retain(|lobe| lobe.iter().any(|p| p.1 != ground));
    out
}

/// How bright a row is. Rows recede into the well, and those near the sounding frame light up.
fn row_ink(style: &WavetableStyle, at: f32, scene: &Scene) -> Rgba {
    if at < scene.used - 1e-3 {
        return style.dim.opacity(0.3);
    }
    let near = (1.0 - (at - scene.hot_at).abs() * 5.0).max(0.0);
    blend(style.ink, style.hot, near).opacity(0.62 - 0.36 * at + 0.2 * near)
}

fn lines(window: &mut Window, view: &Projection, style: &WavetableStyle, scene: &Scene) {
    let floor = [(0.0, 0.0), (1.0, 0.0), (1.0, 1.0), (0.0, 1.0), (0.0, 0.0)];
    stroke(
        window,
        floor.map(|(x, z)| view.at(x, -1.0, z)),
        1.0,
        style.dim.opacity(0.55),
    );
    let last = scene.rows.len() - 1;
    let stride = view.stride(scene.rows.len(), 2.4);
    for i in (0..=last).rev().step_by(stride) {
        let at = i as f32 / last.max(1) as f32;
        let row = &scene.rows[i];
        // Hides most of what is behind. A trace of it keeps the shape of the table readable.
        for part in lobes(row, -1.0) {
            let points = part.iter().map(|(x, y)| view.at(*x, *y, at));
            area(window, points, style.well.opacity(0.78));
        }
        stroke(window, view.along(row, at), 1.0, row_ink(style, at, scene));
    }
    if let Some((cycle, at)) = scene.set {
        stroke(window, view.along(cycle, at), 1.0, style.hot.opacity(0.8));
    }
    for lobe in lobes(scene.hot, scene.ground) {
        let points = lobe.iter().map(|(x, y)| view.at(*x, *y, scene.hot_at));
        area(window, points, style.hot.opacity(0.2));
    }
    for (width, alpha) in [(9.0, 0.10), (5.0, 0.18)] {
        if style.glow > 0.0 {
            let light = style.hot.opacity(alpha * style.glow);
            stroke(window, view.along(scene.hot, scene.hot_at), width, light);
        }
    }
    stroke(window, view.along(scene.hot, scene.hot_at), 2.0, style.hot);
}

/// The same landscape on a lamp matrix: a lamp is one row's or it is off.
fn dots(
    window: &mut Window,
    bounds: Bounds<Pixels>,
    view: &Projection,
    style: &WavetableStyle,
    scene: &Scene,
) {
    const OFF: u8 = 0;
    const SET: u8 = 200;
    const HOT: u8 = 255;
    let scale = window.scale_factor();
    let snap = |x: f32| (x * scale).round() / scale;
    let pitch = snap(3.0).max(1.0);
    let lamp = snap(2.0).max(0.5);
    let (left, top) = (snap(bounds.origin.x.0), snap(bounds.origin.y.0));
    let columns = (bounds.size.width.0 / pitch) as usize;
    let lines = (bounds.size.height.0 / pitch) as usize;
    let mut lit = vec![OFF; columns * lines];

    let mut draw = |cycle: &Cycle, at: f32, level: u8, hides: bool| {
        let start = view.at(0.0, 0.0, at).x.0;
        let mut previous = None;
        for column in 0..columns {
            let x = left + (column as f32 + 0.5) * pitch;
            let phase = (x - start) / view.phase[0];
            if !(0.0..=1.0).contains(&phase) {
                continue;
            }
            let index = phase * (POINTS - 1) as f32;
            let (i, t) = ((index as usize).min(POINTS - 2), index.fract());
            let y = cycle[i] + (cycle[i + 1] - cycle[i]) * t;
            let line = |level: f32| {
                let y = view.at(phase, level, at).y.0;
                (((y - top) / pitch) as usize).min(lines.saturating_sub(1))
            };
            let here = line(y);
            if hides {
                for l in here..=line(-1.0) {
                    lit[l * columns + column] = OFF;
                }
            }
            // Joins steep parts, which would otherwise be loose dots.
            let from: usize = previous.unwrap_or(here);
            let span = match from.cmp(&here) {
                std::cmp::Ordering::Less => from + 1..=here,
                std::cmp::Ordering::Equal => here..=here,
                std::cmp::Ordering::Greater => here..=from - 1,
            };
            for l in span {
                lit[l * columns + column] = level;
            }
            previous = Some(here);
        }
    };
    if lines > 0 {
        let last = scene.rows.len() - 1;
        let stride = view.stride(scene.rows.len(), 2.0 * pitch);
        for i in (0..=last).rev().step_by(stride) {
            let at = i as f32 / last.max(1) as f32;
            let level = if at < scene.used - 1e-3 {
                28
            } else {
                110 - (60.0 * at) as u8
            };
            draw(&scene.rows[i], at, level, true);
        }
        if let Some((cycle, at)) = scene.set {
            draw(cycle, at, SET, false);
        }
        draw(scene.hot, scene.hot_at, HOT, false);
    }

    let mut lamps: Vec<(u8, Rect)> = lit
        .iter()
        .enumerate()
        .map(|(i, level)| {
            let x = left + (i % columns) as f32 * pitch;
            let y = top + (i / columns) as f32 * pitch;
            let rect = Rect {
                x,
                y,
                width: lamp,
                height: lamp,
            };
            (*level, rect)
        })
        .collect();
    lamps.sort_by_key(|(level, _)| *level);
    for group in lamps.chunk_by(|a, b| a.0 == b.0) {
        let color = match group[0].0 {
            OFF => style.dim.opacity(0.32),
            HOT => style.hot,
            level => blend(style.well, style.ink, f32::from(level) / 255.0),
        };
        if group[0].0 == HOT && style.glow > 0.0 {
            let reach = pitch * 0.5;
            let halo: Vec<Rect> = group
                .iter()
                .map(|(_, r)| Rect {
                    x: r.x - reach,
                    y: r.y - reach,
                    width: r.width + 2.0 * reach,
                    height: r.height + 2.0 * reach,
                })
                .collect();
            for rect in halo {
                window.paint_disjoint_solid_quads(&[rect], style.hot.opacity(0.14 * style.glow));
            }
        }
        let rects: Vec<Rect> = group.iter().map(|(_, r)| *r).collect();
        window.paint_disjoint_solid_quads(&rects, color);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lobes_split_where_the_wave_changes_sign() {
        let sine: Cycle =
            std::array::from_fn(|i| (i as f32 / 128.0 * std::f32::consts::TAU + 0.1).sin());
        let all = lobes(&sine, 0.0);
        assert_eq!(all.len(), 3);
        for lobe in &all {
            assert!(lobe[0].1 == 0.0 && lobe[lobe.len() - 1].1 == 0.0);
            let above = lobe.iter().all(|p| p.1 >= 0.0);
            assert!(above || lobe.iter().all(|p| p.1 <= 0.0));
        }
        assert!(lobes(&[0.0; POINTS], 0.0).is_empty());
        // A hill, flat ground and another hill, all above the ground.
        let hills: Cycle = std::array::from_fn(|i| if (40..80).contains(&i) { -1.0 } else { 0.5 });
        assert_eq!(lobes(&hills, -1.0).len(), 2);
    }

    #[test]
    fn the_box_fits_every_shape_of_display() {
        for (w, h) in [(120.0, 60.0), (320.0, 180.0), (900.0, 90.0), (100.0, 400.0)] {
            for yaw in [0.0, 0.49, 0.7] {
                for pitch in [0.0, 0.56, 1.5] {
                    let bounds = Bounds::from_xywh(10.0, 20.0, w, h);
                    let view = Projection::fit(bounds, Camera { yaw, pitch });
                    assert!(view.height > 0.0 && view.table[1] < 0.0);
                    for corner in 0..8 {
                        let bit = |n: u32| (corner >> n & 1) as f32;
                        let p = view.at(bit(0), bit(1) * 2.0 - 1.0, bit(2));
                        let (x, y) = (p.x.0 - 10.0, p.y.0 - 20.0);
                        assert!(
                            (-0.01..=w + 0.01).contains(&x) && (-0.01..=h + 0.01).contains(&y),
                            "{w}x{h} yaw {yaw} pitch {pitch}: {x},{y}"
                        );
                    }
                }
            }
        }
    }
}
