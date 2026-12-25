//! Infinite canvas domain model for the Workbench: camera math, frame layout, snapping,
//! hit testing, free-slot placement, pending-build package pairing, cached frame pictures,
//! and versioned `canvas.json` persistence.

use std::borrow::Cow;
use std::collections::{HashMap, HashSet};
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use serde::{Deserialize, Serialize};

use super::host::RgbaFrame;
use super::png;
use super::project::{Discovery, Preset, Target};
use super::qoi;

/// Dot grid spacing in canvas units.
pub const GRID_STEP: f32 = 24.0;
/// Minimum canvas zoom (5%, allowing 120+ frames to fit comfortably in view).
pub const MIN_ZOOM: f32 = 0.05;
/// Maximum canvas zoom (200%).
pub const MAX_ZOOM: f32 = 2.0;
/// Frame drag snap grid in canvas units.
pub const SNAP_UNIT: f32 = 8.0;
/// Spacing between auto-placed frames in canvas units.
pub const SLOT_GAP: f32 = 48.0;
/// Title bar height at 100% zoom in canvas units.
pub const TITLE_BAR_H: f32 = 28.0;
/// Minimum screen height of a frame's title bar when zoomed out.
pub const TITLE_BAR_MIN_H: f32 = 20.0;
/// Maximum screen height of a frame's title bar when zoomed in.
pub const TITLE_BAR_MAX_H: f32 = 32.0;
/// Starting canvas X for auto-placed frames.
pub const SLOT_ORIGIN_X: f32 = 48.0;
/// Starting canvas Y for auto-placed frames.
pub const SLOT_ORIGIN_Y: f32 = 48.0;
/// Right edge where auto-placed rows wrap (fits three 480-wide frames with 48-unit gaps; 4th wraps).
pub const ROW_WRAP_MAX_X: f32 = 1632.0;
/// Margin in screen pixels used by Fit All and Bring Into View.
pub const FIT_MARGIN: f32 = 48.0;
/// Longest side in pixels for Tier 1 overview thumbnails (160×120 for 4:3 frames ≈ 76.8 KB RGBA).
pub const THUMB_MAX_SIDE: u32 = 160;
/// Screen width (CSS px) above which a visible held frame pulls its Tier 2 full-res QOI texture.
pub const HIGH_RES_MIN_SCREEN_W: f32 = 220.0;

/// The `canvas.json` layout version this desk writes.
const CANVAS_VERSION: u32 = 2;
/// The largest `canvas.json` read; matches `ProjectStore`.
const MAX_CANVAS_BYTES: u64 = 4 << 20;
/// The largest cached frame PNG read from disk (16 MiB).
const MAX_CACHED_PNG_BYTES: u64 = 16 << 20;

/// Unique identity of one frame: its workspace root, package name and, for an app that declares
/// several views, the view.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq, Hash)]
pub struct AppKey {
    /// The workspace root reported by `cargo metadata`.
    pub workspace: PathBuf,
    /// The package name.
    pub package: String,
    /// The declared view, or `None` when the package is one whole view.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub view: Option<String>,
}

impl AppKey {
    /// Creates the [`AppKey`] of a package that is one whole view.
    pub fn new(workspace: impl Into<PathBuf>, package: impl Into<String>) -> Self {
        Self {
            workspace: workspace.into(),
            package: package.into(),
            view: None,
        }
    }

    /// Creates the [`AppKey`] of declared view `view` of `package`.
    pub fn of_view(
        workspace: impl Into<PathBuf>,
        package: impl Into<String>,
        view: impl Into<String>,
    ) -> Self {
        Self {
            view: Some(view.into()),
            ..Self::new(workspace, package)
        }
    }

    /// Creates the [`AppKey`] of `target` in `workspace`.
    pub fn of(workspace: &Path, target: &Target) -> Self {
        Self {
            workspace: workspace.to_path_buf(),
            package: target.package.clone(),
            view: target.view.clone(),
        }
    }

    /// Returns what tells this frame apart from the others of its workspace, which also names
    /// its node on the bus.
    pub fn slug(&self) -> String {
        app_slug(&self.package, self.view.as_deref())
    }
}

/// Returns `package`, or `package--view` for a declared view.
pub fn app_slug(package: &str, view: Option<&str>) -> String {
    match view {
        Some(view) => format!("{package}--{view}"),
        None => package.to_owned(),
    }
}

/// One value per frame, found by workspace, package and view without allocating a key.
#[derive(Clone, Debug, PartialEq)]
struct FrameMap<T>(HashMap<PathBuf, HashMap<String, Vec<(Option<String>, T)>>>);

impl<T> Default for FrameMap<T> {
    fn default() -> Self {
        Self(HashMap::new())
    }
}

impl<T> FrameMap<T> {
    fn get(&self, workspace: &Path, package: &str, view: Option<&str>) -> Option<&T> {
        self.0
            .get(workspace)?
            .get(package)?
            .iter()
            .find(|(v, _)| v.as_deref() == view)
            .map(|(_, value)| value)
    }

    /// Stores `value` and returns whether `key` was new.
    fn insert(&mut self, key: &AppKey, value: T) -> bool {
        let views = self
            .0
            .entry(key.workspace.clone())
            .or_default()
            .entry(key.package.clone())
            .or_default();
        if let Some(slot) = views.iter_mut().find(|(v, _)| *v == key.view) {
            slot.1 = value;
            return false;
        }
        views.push((key.view.clone(), value));
        true
    }

    /// Forgets `key` and returns whether it was there.
    fn remove(&mut self, key: &AppKey) -> bool {
        let Some(views) = self
            .0
            .get_mut(&key.workspace)
            .and_then(|packages| packages.get_mut(&key.package))
        else {
            return false;
        };
        let before = views.len();
        views.retain(|(v, _)| *v != key.view);
        views.len() != before
    }
}

/// Infinite canvas camera: `screen = pan + canvas * zoom`.
#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq)]
pub struct Camera {
    /// Horizontal pan in screen logical pixels.
    #[serde(default)]
    pub pan_x: f32,
    /// Vertical pan in screen logical pixels.
    #[serde(default)]
    pub pan_y: f32,
    /// Zoom factor in `[MIN_ZOOM, MAX_ZOOM]`.
    #[serde(default = "default_zoom")]
    pub zoom: f32,
}

fn default_zoom() -> f32 {
    1.0
}

impl Default for Camera {
    fn default() -> Self {
        Self {
            pan_x: 0.0,
            pan_y: 0.0,
            zoom: 1.0,
        }
    }
}

impl Camera {
    /// Sanitizes non-finite pan/zoom values and clamps zoom to `[MIN_ZOOM, MAX_ZOOM]`.
    pub fn sanitized(self) -> Self {
        let pan_x = if self.pan_x.is_finite() {
            self.pan_x
        } else {
            0.0
        };
        let pan_y = if self.pan_y.is_finite() {
            self.pan_y
        } else {
            0.0
        };
        let zoom = if self.zoom.is_finite() && self.zoom > 0.0 {
            self.zoom.clamp(MIN_ZOOM, MAX_ZOOM)
        } else {
            1.0
        };
        Self { pan_x, pan_y, zoom }
    }

    /// Maps a canvas-space point to canvas-local screen pixels.
    pub fn canvas_to_screen(self, pt: (f32, f32)) -> (f32, f32) {
        (self.pan_x + pt.0 * self.zoom, self.pan_y + pt.1 * self.zoom)
    }

    /// Maps a canvas-local screen pixel point to canvas coordinates.
    pub fn screen_to_canvas(self, pt: (f32, f32)) -> (f32, f32) {
        let z = self.zoom.clamp(MIN_ZOOM, MAX_ZOOM);
        ((pt.0 - self.pan_x) / z, (pt.1 - self.pan_y) / z)
    }

    /// Multiplies zoom by `factor`, keeping the canvas point under `screen_pt` fixed.
    pub fn zoom_about(&mut self, screen_pt: (f32, f32), factor: f32) {
        if !factor.is_finite() || factor <= 0.0 {
            return;
        }
        self.set_zoom_about(screen_pt, self.zoom * factor);
    }

    /// Sets zoom to `target_zoom` (clamped), keeping the canvas point under `screen_pt` fixed.
    pub fn set_zoom_about(&mut self, screen_pt: (f32, f32), target_zoom: f32) {
        if !target_zoom.is_finite() || target_zoom <= 0.0 {
            return;
        }
        let next = target_zoom.clamp(MIN_ZOOM, MAX_ZOOM);
        let ratio = next / self.zoom.clamp(MIN_ZOOM, MAX_ZOOM);
        self.pan_x = screen_pt.0 + (self.pan_x - screen_pt.0) * ratio;
        self.pan_y = screen_pt.1 + (self.pan_y - screen_pt.1) * ratio;
        self.zoom = next;
    }

    /// Fits all `rects` inside `viewport` with `margin` pixels on every side. Caps zoom at
    /// `1.0` so a single small frame is not blown up beyond 100%. Resets to default when
    /// `rects` is empty.
    pub fn fit_all(&mut self, rects: &[CanvasRect], viewport: (f32, f32), margin: f32) {
        if rects.is_empty() || viewport.0 <= 0.0 || viewport.1 <= 0.0 {
            *self = Self::default();
            return;
        }
        let mut min_x = f32::INFINITY;
        let mut min_y = f32::INFINITY;
        let mut max_x = f32::NEG_INFINITY;
        let mut max_y = f32::NEG_INFINITY;
        for r in rects {
            min_x = min_x.min(r.x);
            min_y = min_y.min(r.y);
            max_x = max_x.max(r.right());
            max_y = max_y.max(r.bottom());
        }
        let box_w = (max_x - min_x).max(1.0);
        let box_h = (max_y - min_y).max(1.0);
        let avail_w = (viewport.0 - 2.0 * margin).max(1.0);
        let avail_h = (viewport.1 - 2.0 * margin).max(1.0);
        let zoom = (avail_w / box_w).min(avail_h / box_h).clamp(MIN_ZOOM, 1.0);
        let cx = (min_x + max_x) * 0.5;
        let cy = (min_y + max_y) * 0.5;
        self.zoom = zoom;
        self.pan_x = (viewport.0 * 0.5 - cx * zoom).round();
        self.pan_y = (viewport.1 * 0.5 - cy * zoom).round();
    }

    /// Pans the camera so `rect` is inside `viewport` (centered if any edge lies outside the
    /// comfortable margin). Keeps the current zoom.
    pub fn bring_into_view(&mut self, rect: CanvasRect, viewport: (f32, f32), margin: f32) {
        if viewport.0 <= 0.0 || viewport.1 <= 0.0 {
            return;
        }
        let (sx0, sy0) = self.canvas_to_screen((rect.x, rect.y));
        let (sx1, sy1) = self.canvas_to_screen((rect.right(), rect.bottom()));
        let inside = sx0 >= margin
            && sy0 >= margin
            && sx1 <= viewport.0 - margin
            && sy1 <= viewport.1 - margin;
        if inside {
            return;
        }
        let cx = rect.x + rect.w * 0.5;
        let cy = rect.y + rect.h * 0.5;
        self.pan_x = (viewport.0 * 0.5 - cx * self.zoom).round();
        self.pan_y = (viewport.1 * 0.5 - cy * self.zoom).round();
    }
}

/// An axis-aligned rectangle in canvas units.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct CanvasRect {
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
}

impl CanvasRect {
    pub fn right(self) -> f32 {
        self.x + self.w
    }

    pub fn bottom(self) -> f32 {
        self.y + self.h
    }

    /// Returns whether `self` overlaps `other` when expanded by `gap` canvas units.
    pub fn overlaps_with_gap(self, other: Self, gap: f32) -> bool {
        self.x < other.right() + gap
            && self.right() + gap > other.x
            && self.y < other.bottom() + gap
            && self.bottom() + gap > other.y
    }

    pub fn center_x(self) -> f32 {
        self.x + self.w * 0.5
    }

    pub fn center_y(self) -> f32 {
        self.y + self.h * 0.5
    }
}

/// One alignment guide in canvas units. `vertical` is a constant-x line.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct AlignGuide {
    pub vertical: bool,
    pub canvas: f32,
}

/// Snaps moving frames to nearby neighbor edges or centers. Returns the extra
/// canvas delta and the guides that should be drawn.
pub fn align_moving_rects(
    moving: &[CanvasRect],
    others: &[CanvasRect],
    threshold: f32,
) -> (f32, f32, Vec<AlignGuide>) {
    if moving.is_empty() || others.is_empty() || threshold <= 0.0 {
        return (0.0, 0.0, Vec::new());
    }
    let mut best_dx = None;
    let mut best_dy = None;
    let consider = |best: &mut Option<f32>, delta: f32| {
        if delta.abs() <= threshold && best.is_none_or(|cur| delta.abs() < cur.abs()) {
            *best = Some(delta);
        }
    };
    for m in moving {
        let mx = [m.x, m.center_x(), m.right()];
        let my = [m.y, m.center_y(), m.bottom()];
        for o in others {
            for edge in [o.x, o.center_x(), o.right()] {
                for mv in mx {
                    consider(&mut best_dx, edge - mv);
                }
            }
            for edge in [o.y, o.center_y(), o.bottom()] {
                for mv in my {
                    consider(&mut best_dy, edge - mv);
                }
            }
        }
    }
    let dx = best_dx.unwrap_or(0.0);
    let dy = best_dy.unwrap_or(0.0);
    let mut guides = Vec::new();
    for m in moving {
        let aligned = CanvasRect {
            x: m.x + dx,
            y: m.y + dy,
            w: m.w,
            h: m.h,
        };
        for o in others {
            for edge in [o.x, o.center_x(), o.right()] {
                if [aligned.x, aligned.center_x(), aligned.right()]
                    .iter()
                    .any(|v| (*v - edge).abs() < 0.01)
                    && !guides
                        .iter()
                        .any(|g: &AlignGuide| g.vertical && (g.canvas - edge).abs() < 0.01)
                {
                    guides.push(AlignGuide {
                        vertical: true,
                        canvas: edge,
                    });
                }
            }
            for edge in [o.y, o.center_y(), o.bottom()] {
                if [aligned.y, aligned.center_y(), aligned.bottom()]
                    .iter()
                    .any(|v| (*v - edge).abs() < 0.01)
                    && !guides
                        .iter()
                        .any(|g: &AlignGuide| !g.vertical && (g.canvas - edge).abs() < 0.01)
                {
                    guides.push(AlignGuide {
                        vertical: false,
                        canvas: edge,
                    });
                }
            }
        }
    }
    (dx, dy, guides)
}

/// An axis-aligned rectangle in canvas-local screen logical pixels.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ScreenRect {
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
}

impl ScreenRect {
    pub fn right(self) -> f32 {
        self.x + self.w
    }

    pub fn bottom(self) -> f32 {
        self.y + self.h
    }

    /// Half-open containment `[x, right) × [y, bottom)`.
    pub fn contains(self, pt: (f32, f32)) -> bool {
        pt.0 >= self.x && pt.0 < self.right() && pt.1 >= self.y && pt.1 < self.bottom()
    }

    /// Returns whether this rect overlaps `other` with a positive area.
    pub fn intersects(self, other: Self) -> bool {
        self.x < other.right()
            && self.right() > other.x
            && self.y < other.bottom()
            && self.bottom() > other.y
    }

    /// Returns whether this rect intersects the viewport `[0, vw] × [0, vh]` expanded by `pad`.
    pub fn intersects_viewport(self, viewport: (f32, f32), pad: f32) -> bool {
        self.right() + pad >= 0.0
            && self.x - pad <= viewport.0
            && self.bottom() + pad >= 0.0
            && self.y - pad <= viewport.1
    }
}

/// Builds a screen-space marquee from two canvas-local pointer positions.
pub fn marquee_screen_rect(start: (f32, f32), current: (f32, f32)) -> ScreenRect {
    let x = start.0.min(current.0);
    let y = start.1.min(current.1);
    ScreenRect {
        x,
        y,
        w: (start.0 - current.0).abs(),
        h: (start.1 - current.1).abs(),
    }
}

/// Returns keys of visible frames whose outer screen rects intersect `marquee`.
pub fn frames_in_marquee(
    frames: &[&FrameRecord],
    camera: Camera,
    marquee: ScreenRect,
) -> Vec<AppKey> {
    if marquee.w <= 0.0 || marquee.h <= 0.0 {
        return Vec::new();
    }
    frames
        .iter()
        .filter(|f| {
            frame_screen_rects(f.x, f.y, f.preset, camera)
                .outer
                .intersects(marquee)
        })
        .map(|f| f.key())
        .collect()
}

/// Visual rectangles of one frame in canvas-local screen pixels.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct FrameScreenRects {
    /// Whole frame (title bar stacked directly over content).
    pub outer: ScreenRect,
    /// Draggable title bar strip above the content.
    pub title_bar: ScreenRect,
    /// Module picture area (scales strictly affinely with `camera.zoom`).
    pub content: ScreenRect,
}

/// Snaps `v` to the nearest [`SNAP_UNIT`] (8 canvas units).
pub fn snap(v: f32) -> f32 {
    if !v.is_finite() {
        return 0.0;
    }
    (v / SNAP_UNIT).round() * SNAP_UNIT
}

/// Snaps `v` upward to the next [`SNAP_UNIT`] multiple.
pub fn snap_ceil(v: f32) -> f32 {
    if !v.is_finite() {
        return 0.0;
    }
    (v / SNAP_UNIT).ceil() * SNAP_UNIT
}

/// Snaps `(x, y)` to the 8-unit canvas grid.
pub fn snap_point(x: f32, y: f32) -> (f32, f32) {
    (snap(x), snap(y))
}

/// Returns a frame's outer size in canvas units (`(w, TITLE_BAR_H + h)`).
pub fn frame_canvas_size(preset: Preset) -> (f32, f32) {
    let (w, h) = preset.fixed_dims();
    (w as f32, TITLE_BAR_H + h as f32)
}

/// Returns a frame's outer rectangle in canvas units.
pub fn frame_canvas_rect(x: f32, y: f32, preset: Preset) -> CanvasRect {
    let (w, h) = frame_canvas_size(preset);
    CanvasRect { x, y, w, h }
}

/// Computes the screen-space rectangles for a frame at canvas `(x, y)` with `preset`.
///
/// The content area sits at `(x, y + TITLE_BAR_H)` in canvas space and transforms strictly
/// affinely with `camera`, while the title bar sits flush above it with a legible screen
/// height clamped to `[TITLE_BAR_MIN_H, TITLE_BAR_MAX_H]`. At 100% zoom the title bar is
/// exactly `TITLE_BAR_H` pixels tall and `outer.y == camera.pan_y + y`.
pub fn frame_screen_rects(x: f32, y: f32, preset: Preset, camera: Camera) -> FrameScreenRects {
    let (cw, ch) = preset.fixed_dims();
    let z = camera.zoom.clamp(MIN_ZOOM, MAX_ZOOM);
    let (cx, cy) = camera.canvas_to_screen((x, y + TITLE_BAR_H));
    let content_w = cw as f32 * z;
    let content_h = ch as f32 * z;
    let min_title_h = if z < 0.25 { 4.0 } else { TITLE_BAR_MIN_H };
    let title_h = (TITLE_BAR_H * z).clamp(min_title_h, TITLE_BAR_MAX_H);
    let title_bar = ScreenRect {
        x: cx,
        y: cy - title_h,
        w: content_w,
        h: title_h,
    };
    let content = ScreenRect {
        x: cx,
        y: cy,
        w: content_w,
        h: content_h,
    };
    let outer = ScreenRect {
        x: cx,
        y: title_bar.y,
        w: content_w,
        h: title_h + content_h,
    };
    FrameScreenRects {
        outer,
        title_bar,
        content,
    }
}

/// Maps a canvas-local screen point `local` into module-logical coordinates inside `content`.
/// Points outside `content` return `None` unless `clamp` is true (pointer captured).
pub fn screen_to_module(
    local: (f32, f32),
    content: ScreenRect,
    logical_size: (f32, f32),
    clamp: bool,
) -> Option<(f32, f32)> {
    if content.w <= 0.0
        || content.h <= 0.0
        || !local.0.is_finite()
        || !local.1.is_finite()
        || logical_size.0 <= 0.0
        || logical_size.1 <= 0.0
    {
        return None;
    }
    let u = (local.0 - content.x) / content.w;
    let v = (local.1 - content.y) / content.h;
    let inside = (0.0..1.0).contains(&u) && (0.0..1.0).contains(&v);
    if !inside && !clamp {
        return None;
    }
    Some((
        u.clamp(0.0, 1.0) * logical_size.0,
        v.clamp(0.0, 1.0) * logical_size.1,
    ))
}

/// What a canvas-local pointer hit.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CanvasHit {
    /// Hit a frame's title bar.
    TitleBar(AppKey),
    /// Hit a frame's content area.
    Content(AppKey),
    /// Hit the pending "New app" ghost frame.
    Ghost,
    /// Hit empty canvas background.
    Empty,
}

/// Hit-tests `local` (canvas-local screen pixels) against visible `frames` and optional
/// `ghost_pos`. The `selected` frame sits on top and is tested first; remaining frames are
/// tested in reverse order (topmost drawn first), then the ghost frame.
pub fn hit_test(
    local: (f32, f32),
    frames: &[&FrameRecord],
    selected: Option<&AppKey>,
    ghost_pos: Option<(f32, f32)>,
    camera: Camera,
) -> CanvasHit {
    let check_frame = |f: &FrameRecord| -> Option<CanvasHit> {
        let rects = frame_screen_rects(f.x, f.y, f.preset, camera);
        if rects.title_bar.contains(local) {
            Some(CanvasHit::TitleBar(f.key()))
        } else if rects.content.contains(local) {
            Some(CanvasHit::Content(f.key()))
        } else {
            None
        }
    };
    if let Some(sel) = selected {
        if let Some(f) = frames.iter().find(|f| &f.key() == sel) {
            if let Some(hit) = check_frame(f) {
                return hit;
            }
        }
    }
    for f in frames.iter().rev() {
        if selected.is_some_and(|sel| sel == &f.key()) {
            continue;
        }
        if let Some(hit) = check_frame(f) {
            return hit;
        }
    }
    if let Some((gx, gy)) = ghost_pos {
        let rects = frame_screen_rects(gx, gy, Preset::Medium, camera);
        if rects.outer.contains(local) {
            return CanvasHit::Ghost;
        }
    }
    CanvasHit::Empty
}

/// Finds the first free snapped slot for a frame of outer canvas size `size`, placing items
/// left-to-right then down with [`SLOT_GAP`] (48 canvas units) clearance around `existing`.
/// Small frames wrap at [`ROW_WRAP_MAX_X`] (3 per row); wider frames (such as Medium 800×600
/// sandboxes) always get at least 2 columns per row instead of stacking in a vertical tower.
pub fn place_free_slot(existing: &[CanvasRect], size: (f32, f32)) -> (f32, f32) {
    let (w, h) = (size.0.max(1.0), size.1.max(1.0));
    let row_wrap_max_x = ROW_WRAP_MAX_X.max(SLOT_ORIGIN_X + w * 2.0 + SLOT_GAP);
    let mut y = SLOT_ORIGIN_Y;
    for _row in 0..512 {
        let mut x = SLOT_ORIGIN_X;
        let mut next_row_y = f32::INFINITY;
        loop {
            let cand = CanvasRect { x, y, w, h };
            let blocker = existing
                .iter()
                .find(|e| cand.overlaps_with_gap(**e, SLOT_GAP));
            let Some(blocker) = blocker else {
                return (x, y);
            };
            next_row_y = next_row_y.min(snap_ceil(blocker.bottom() + SLOT_GAP));
            let next_x = snap_ceil(blocker.right() + SLOT_GAP);
            if next_x + w <= row_wrap_max_x {
                x = next_x;
            } else {
                break;
            }
        }
        y = if next_row_y.is_finite() && next_row_y > y {
            next_row_y
        } else {
            snap_ceil(y + h + SLOT_GAP)
        };
    }
    (SLOT_ORIGIN_X, y)
}

/// Finds the free snapped position nearest to canvas `center` (centering the frame on
/// `center` when that spot is clear), keeping [`SLOT_GAP`] clearance from `existing`.
pub fn nearest_free_spot(
    existing: &[CanvasRect],
    center: (f32, f32),
    size: (f32, f32),
) -> (f32, f32) {
    let (w, h) = (size.0.max(1.0), size.1.max(1.0));
    let base = snap_point(center.0 - w * 0.5, center.1 - h * 0.5);
    let is_free = |x: f32, y: f32| {
        let cand = CanvasRect { x, y, w, h };
        !existing
            .iter()
            .any(|e| cand.overlaps_with_gap(*e, SLOT_GAP))
    };
    if is_free(base.0, base.1) {
        return base;
    }
    let step = SLOT_GAP;
    let mut best: Option<((f32, f32), f32)> = None;
    for radius in 1i32..=24 {
        for dy in -radius..=radius {
            for dx in -radius..=radius {
                if dx.abs() != radius && dy.abs() != radius {
                    continue;
                }
                let cx = snap(base.0 + dx as f32 * step);
                let cy = snap(base.1 + dy as f32 * step);
                if !is_free(cx, cy) {
                    continue;
                }
                let fx = cx + w * 0.5 - center.0;
                let fy = cy + h * 0.5 - center.1;
                let dist2 = fx * fx + fy * fy;
                if best.is_none_or(|(_, b)| dist2 < b) {
                    best = Some(((cx, cy), dist2));
                }
            }
        }
        if let Some((_, best_d2)) = best {
            let min_possible = ((radius as f32) * step).powi(2);
            if best_d2 <= min_possible {
                break;
            }
        }
    }
    best.map(|(pt, _)| pt)
        .unwrap_or_else(|| place_free_slot(existing, size))
}

/// Returns the first package in `d` that was not in `existing_packages` when an app build
/// started: one that declares its views, even before any of them runs, else one that is a whole
/// view and can.
pub fn pair_new_package<'a>(
    d: &'a Discovery,
    existing_packages: &HashSet<String>,
) -> Option<&'a str> {
    let planned = d.apps.iter().map(|a| a.package.as_str());
    let runnable = d
        .targets
        .iter()
        .filter(|t| t.ok_has_host)
        .map(|t| t.package.as_str());
    planned
        .chain(runnable)
        .find(|package| !existing_packages.contains(*package))
}

/// Horizontal space between views on an app's canvas, wide enough for a labelled arrow.
pub const VIEW_GAP_X: f32 = 176.0;
/// Vertical space between rows of views on an app's canvas.
pub const VIEW_GAP_Y: f32 = 128.0;

/// Returns where view `index` of `count` goes on its app's canvas, for views of size `preset`:
/// rows of two, or of three once there are more than four views.
pub fn view_slot(index: usize, count: usize, preset: Preset) -> (f32, f32) {
    let columns = if count > 4 { 3 } else { 2 };
    let (w, h) = frame_canvas_size(preset);
    snap_point(
        SLOT_ORIGIN_X + (index % columns) as f32 * (w + VIEW_GAP_X),
        SLOT_ORIGIN_Y + (index / columns) as f32 * (h + VIEW_GAP_Y),
    )
}

fn default_frame_preset() -> Preset {
    Preset::Small
}

fn default_frame_scale() -> f32 {
    1.0
}

/// Intended release layout, independent of the preview frame and design system.
#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ReleaseTarget {
    DesktopApp {
        /// Older frames predate platform choice and read as Linux.
        #[serde(default)]
        platform: DesktopPlatform,
    },
    AudioPlugin {
        #[serde(default)]
        live_height: bool,
    },
}

/// Window conventions for a desktop app release.
#[derive(Serialize, Deserialize, Clone, Copy, Debug, Default, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum DesktopPlatform {
    #[default]
    Linux,
    #[serde(rename = "macos")]
    MacOs,
    Windows,
}

impl DesktopPlatform {
    pub const ALL: [Self; 3] = [Self::Linux, Self::MacOs, Self::Windows];
}

/// What one canvas shows: where the camera is, what is selected and which places are named.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Default)]
#[serde(default)]
pub struct CanvasScene {
    /// Camera pan and zoom.
    pub camera: Camera,
    /// The primary selected frame, or `None` for the whole canvas.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub selected: Option<AppKey>,
    /// Every selected frame, including `selected`.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub selection: Vec<AppKey>,
    /// Named sections and views of the canvas.
    pub places: Places,
}

impl CanvasScene {
    fn sanitize(&mut self) {
        self.camera = self.camera.sanitized();
        for view in &mut self.places.views {
            view.camera = view.camera.sanitized();
        }
    }
}

/// The canvas of one app. It exists before the app does: `package` is filled in once the agent
/// has added one.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct AppCanvas {
    /// Stable id, unique in the store.
    pub id: String,
    /// The name people see.
    pub name: String,
    /// The workspace the app lives in, once one is known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workspace: Option<PathBuf>,
    /// The app's package, once it exists.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub package: Option<String>,
    /// What it shows, kept while another canvas is shown.
    #[serde(flatten)]
    pub scene: CanvasScene,
    /// Versioned Workbench design system every view of the app uses.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub design_system: Option<String>,
    /// Release layout chosen for the whole app.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub release_target: Option<ReleaseTarget>,
    /// The agent thread that builds the app, so its conversation survives a restart.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub thread: Option<String>,
    /// Packages the workspace already had when the app was asked for, until its own appears.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub existing: Vec<String>,
}

impl AppCanvas {
    /// Returns whether this is the canvas of `package` in `workspace`.
    pub fn holds(&self, workspace: &Path, package: &str) -> bool {
        self.package.as_deref() == Some(package) && self.workspace.as_deref() == Some(workspace)
    }

    /// Returns whether nothing was ever asked for on this canvas.
    pub fn is_blank(&self) -> bool {
        self.package.is_none() && self.thread.is_none()
    }
}

/// One frame's persisted placement and size on a Workbench canvas.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct FrameRecord {
    /// The workspace root of the app's project.
    pub workspace: PathBuf,
    /// The package name.
    pub package: String,
    /// The declared view, or `None` when the package is one whole view.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub view: Option<String>,
    /// Canvas X coordinate (snapped to 8 units).
    pub x: f32,
    /// Canvas Y coordinate (snapped to 8 units).
    pub y: f32,
    /// Fixed size preset (default `Preset::Small`, 480×280).
    #[serde(default = "default_frame_preset")]
    pub preset: Preset,
    /// Module scale (`1.0`, `1.5`, `2.0`).
    #[serde(default = "default_frame_scale")]
    pub scale: f32,
    /// Explicit scale choices, including 1×, override the display backing scale.
    #[serde(default)]
    pub scale_locked: bool,
    /// Versioned Workbench design system chosen during chat setup.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub design_system: Option<String>,
    /// Older and imported frames have no release preference.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub release_target: Option<ReleaseTarget>,
}

impl FrameRecord {
    /// Pixel density for the worker, independent of canvas zoom.
    pub fn preview_scale(&self, display_scale: f32) -> f32 {
        if self.scale_locked {
            self.scale
        } else {
            display_scale
        }
    }

    /// Returns this frame's [`AppKey`].
    pub fn key(&self) -> AppKey {
        AppKey {
            workspace: self.workspace.clone(),
            package: self.package.clone(),
            view: self.view.clone(),
        }
    }

    /// Returns whether this is the frame of `key`, without cloning.
    pub fn is(&self, key: &AppKey) -> bool {
        self.package == key.package && self.view == key.view && self.workspace == key.workspace
    }

    /// Returns this frame's outer rectangle in canvas units.
    pub fn canvas_rect(&self) -> CanvasRect {
        frame_canvas_rect(self.x, self.y, self.preset)
    }
}

/// Target crate shape for new apps.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TargetShape {
    /// Native Workbench cdylib module (`HostView` + `gedk_module`, hot-reload with state carry).
    Module,
    /// Open-lovable-style single-binary Cargo sandbox (`create_app(app: &mut App) -> Entity<AppView>`),
    /// hosted live on the Workbench canvas via an auto-generated adapter.
    #[default]
    Sandbox,
}

impl TargetShape {
    pub fn label(self) -> &'static str {
        match self {
            TargetShape::Module => "Module (HostView cdylib)",
            TargetShape::Sandbox => "Sandbox (create_app binary)",
        }
    }

    pub fn short_label(self) -> &'static str {
        match self {
            TargetShape::Module => "module",
            TargetShape::Sandbox => "sandbox",
        }
    }
}

fn default_true() -> bool {
    true
}

/// Workbench guardrails shared by new app conversations and frame fixes.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RailsConfig {
    /// Lock generation to Rust + `gedk` only (forbid React/HTML/CSS/JS, no emojis, rich UI).
    #[serde(default = "default_true")]
    pub strict_gedk: bool,
    /// Inject the verified `gedk` layout/theme/controls API cheat sheet.
    #[serde(default = "default_true")]
    pub api_cheat_sheet: bool,
    /// Pass `--offline` to Cargo builds and restrict deps to `gedk` + `std`.
    #[serde(default = "default_true")]
    pub offline_only: bool,
    /// Inject up to 5 rendered Cargo compiler diagnostics into Fix / Build prompts.
    #[serde(default = "default_true")]
    pub attach_build_errors: bool,
    /// Keep `Cargo.toml` pinned to the local `gedk` crate path.
    #[serde(default = "default_true")]
    pub pin_local_gedk: bool,
    /// Inject the verified BEAM/Nerves `{:packet, 4}` Node Bus pub/sub/RPC contract.
    #[serde(default = "default_true")]
    pub beam_node_bus: bool,
    /// Enforce minimal text and forbid big title/brand labels in corners or headers.
    #[serde(default = "default_true")]
    pub minimal_text_style: bool,
    /// Guide task feedback, motion, accessibility and offscreen review.
    #[serde(default = "default_true")]
    pub activity_feedback: bool,
    /// Crate shape for new apps.
    #[serde(default)]
    pub target_shape: TargetShape,
}

impl Default for RailsConfig {
    fn default() -> Self {
        Self {
            strict_gedk: true,
            api_cheat_sheet: true,
            offline_only: true,
            attach_build_errors: true,
            pin_local_gedk: true,
            beam_node_bus: true,
            minimal_text_style: true,
            activity_feedback: true,
            target_shape: TargetShape::Sandbox,
        }
    }
}

impl RailsConfig {
    /// Total number of boolean rails exposed in the Workbench menus.
    pub const TOTAL: usize = 8;

    /// Count of enabled boolean rails.
    pub fn enabled_count(&self) -> usize {
        [
            self.strict_gedk,
            self.api_cheat_sheet,
            self.offline_only,
            self.attach_build_errors,
            self.pin_local_gedk,
            self.beam_node_bus,
            self.minimal_text_style,
            self.activity_feedback,
        ]
        .into_iter()
        .filter(|&b| b)
        .count()
    }

    /// Compact summary shown in the strip / menu and sent to the agent.
    pub fn summary(&self) -> String {
        let mut active = Vec::new();
        if self.strict_gedk {
            active.push("strict-gedk");
        }
        if self.api_cheat_sheet {
            active.push("api-ref");
        }
        if self.offline_only {
            active.push("offline-cargo");
        }
        if self.attach_build_errors {
            active.push("auto-errors");
        }
        if self.pin_local_gedk {
            active.push("local-pin");
        }
        if self.beam_node_bus {
            active.push("beam-node-bus");
        }
        if self.minimal_text_style {
            active.push("minimal-text");
        }
        if self.activity_feedback {
            active.push("activity-feedback");
        }
        let flags = if active.is_empty() {
            "none".to_owned()
        } else {
            active.join(", ")
        };
        format!("{flags} | shape={}", self.target_shape.short_label())
    }

    /// Markdown rails block synced into the workspace's `AGENTS.md`.
    pub fn agents_md_block(&self) -> String {
        let mut out = String::from("## Active Workbench Rails\n\n");
        out.push_str(&format!("- Active preset: `{}`\n", self.summary()));
        if self.strict_gedk {
            out.push_str("- **Strict gedk stack lock:** Write ONLY idiomatic Rust (edition 2024) using `gedk::prelude::*`. Never emit React, JSX, HTML, CSS, Tailwind, or JavaScript. Never use emojis. Populate the initial view with rich, legible domain content.\n");
        }
        if self.minimal_text_style {
            out.push_str("- **Minimal text & no corner labels rail:** Keep panel text minimal: short legends (8.5 px, uppercase or one mono; 8 px at Live height) and no titles, taglines or prose (the host title bar names the plugin). Work at plugin scale, as Vital, Surge XT and Live devices do: an editor as wide as its row of sections (about 440×220 to 610×300) with a preset bar along the top, never a large panel with big controls floating in it. Draw a software instrument by default: solid panels, arc knobs, flat buttons with a hairline edge that fill with the one accent when engaged, red only for stop and clipping, and no wood, screws, gloss or glow. Draw hardware only when the brief names a piece of hardware, and then with restraint: one top-left light, a few materials, shallow caps and little gloss. Run the signal left to right in sections (a flat panel with its title inside, or a ruled title; never cards inside cards); sections sit 6 px apart (4 px in Live), inside a 10 px edge (6 px in Live). Size by importance with three knob sizes at most: hero 36 px, main 28 px, trim 22 px (Live 32/26/21); buttons 28×18 px (Live 24×16), pads 40×26 px (Live 34×22), faders with a hairline slot, a value fill and a thin cap. Controls keep their size and never spread out to fill space: an editor puts the display across the top and its sections in one row under it, and a Live device stacks controls two or three deep to fill 169 px. Print each name once, on the panel or inside the button, without icons; under a knob print its name and then its value in small tabular mono, as a Live device does. Show every switched state: a filled button, or a lamp on hardware; glow belongs to lamps and emissive displays only. Never use a uniform grid of identical keys unless they are grouped by function with spacing and colour, and never put −/+ buttons beside a knob or fader. Draw dragging, active, clipping, disabled and keyboard-focus states.\n");
        }
        if self.activity_feedback {
            out.push_str("\n### Activity feedback roles\n\n");
            out.push_str(super::template::ACTIVITY_RAIL);
            out.push_str("\n\n");
        }
        if self.offline_only {
            out.push_str("- **Offline-only Cargo rail:** Builds execute with `--offline`. Use only `gedk` and Rust `std` (do not add external crates.io packages).\n");
        }
        if self.pin_local_gedk {
            out.push_str("- **Pinned local `gedk`:** Never alter or remove the local path / workspace `gedk` dependency in `Cargo.toml`.\n");
        }
        match self.target_shape {
            TargetShape::Module => {
                out.push_str(&format!("\n```toml\n{}```\n```rust\n{}```\n",super::template::member_manifest("<name>"),super::template::member_source("<name>")));
                out.push_str("- **Target shape (`module`):** Build a `[\"cdylib\", \"rlib\"]` workspace member exporting `gedk_module` and implementing `HostView` + `Render`.\n");
            }
            TargetShape::Sandbox => {
                out.push_str(
                    "- **Target shape (`sandbox`)** Build a sandbox library and standalone binary. Add `\"<name>\"` to root `[workspace] members` and create:\n\
                     ```toml\n\
                     # <name>/Cargo.toml\n\
                     [package]\n\
                     name = \"<name>\"\n\
                     version = \"0.1.0\"\n\
                     edition = \"2024\"\n\
                     publish = false\n\n\
                     [dependencies]\n\
                     gedk.workspace = true\n\
                     ```\n\
                     ```rust\n\
                     // <name>/src/lib.rs\n\
                     pub mod app;\n\
                     use gedk::prelude::*;\n\n\
                     pub fn window_options() -> WindowOptions {\n\
                         WindowOptions { title: \"<Title>\".into(), width: 800, height: 600, ..Default::default() }\n\
                     }\n\n\
                     pub fn create_app(app: &mut App) -> Entity<app::AppView> {\n\
                         app.set_theme_family(ThemeFamily::Workbench);\n\
                         let _ = app.load_bundled_fonts();\n\
                         app.new_entity(app::AppView::new)\n\
                     }\n\
                     ```\n\
                     Implement `pub struct AppView` + `impl Render for AppView` in `<name>/src/app.rs` (and `src/main.rs` calling `gedk::run(window_options(), |cx| create_app(cx.app))` using the library imports). Use the requested logical panel dimensions in window_options. For editable patches, declare `pub mod workbench_state;` in lib.rs with a nonzero `pub const SCHEMA: u64`, `pub fn save(view: &AppView) -> Vec<f64>` and `pub fn restore(view: &mut AppView, data: &[f64]) -> bool`. Workbench auto-detects `pub fn create_app(`, hosts it live on the canvas via its Sandbox adapter, and can export/launch it as a BEAM/Nerves OTP Port.\n",
                );
            }
        }
        out.push_str("\n### Plan the views\n\n");
        out.push_str(super::template::VIEW_RAIL);
        out.push('\n');
        if self.beam_node_bus {
            out.push_str("\n### BEAM/Nerves Node Bus Contract\n\n");
            out.push_str(super::node_bus::NODE_BUS_RAIL_CONTRACT);
            out.push('\n');
        }
        if self.api_cheat_sheet {
            out.push_str("\n### Verified `gedk` API Cheat Sheet\n\n");
            out.push_str(super::template::GEDK_API_CHEAT_SHEET);
            out.push('\n');
        }
        out
    }
}

mod layout;
pub use layout::Arrange;

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct Section {
    pub name: String,
    pub members: Vec<AppKey>,
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct SavedView {
    pub name: String,
    pub camera: Camera,
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Default)]
#[serde(default)]
pub struct Places {
    pub sections: Vec<Section>,
    pub views: Vec<SavedView>,
}

#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq)]
#[serde(default)]
pub struct CanvasOptions {
    pub grid_snap: bool,
    pub guides: bool,
    pub minimap: bool,
}

impl Default for CanvasOptions {
    fn default() -> Self {
        Self {
            grid_snap: true,
            guides: true,
            minimap: false,
        }
    }
}

#[derive(Serialize, Deserialize)]
struct CanvasFile {
    #[serde(default)]
    options: CanvasOptions,
    #[serde(default)]
    places: Places,
    #[serde(default)]
    version: u32,
    #[serde(default)]
    camera: Camera,
    #[serde(default)]
    frames: Vec<FrameRecord>,
    #[serde(default)]
    removed: Vec<AppKey>,
    #[serde(default)]
    selected: Option<AppKey>,
    /// Multi-select set. Older files omit this and restore from `selected` alone.
    #[serde(default)]
    selection: Vec<AppKey>,
    #[serde(default)]
    rails: RailsConfig,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    apps: Vec<AppCanvas>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    current: Option<String>,
}

/// Undoable canvas layout: positions, removals, and selection.
#[derive(Clone, Debug, PartialEq)]
pub struct CanvasLayoutSnap {
    pub places: Places,
    pub positions: Vec<(AppKey, f32, f32)>,
    pub removed: Vec<AppKey>,
    pub selected: Option<AppKey>,
    pub selection: Vec<AppKey>,
}

/// Persisted Workbench canvas state, kept in `<data_dir>/canvas.json`.
#[derive(Clone, Debug, PartialEq)]
pub struct CanvasStore {
    pub options: CanvasOptions,
    pub places: Places,
    /// The file the store saves to.
    pub path: PathBuf,
    /// Camera pan and zoom of the canvas being shown.
    pub camera: Camera,
    /// Known frames and their positions/sizes.
    pub frames: Vec<FrameRecord>,
    /// Apps the user took off the canvas (listed under "Off the canvas" in the Apps menu).
    pub removed: Vec<AppKey>,
    /// The primary selected frame of the canvas being shown, if any. Live run, rail, and
    /// reserved keys act on it.
    pub selected: Option<AppKey>,
    /// Every selected frame of that canvas, including [`Self::selected`] when it is set.
    pub selection: Vec<AppKey>,
    /// Canvases that belong to one app each. Every other app sits on the shared canvas.
    pub apps: Vec<AppCanvas>,
    /// The app canvas being shown, or `None` for the shared canvas.
    current: Option<String>,
    /// What the shared canvas shows, while an app canvas is shown.
    shared: CanvasScene,
    /// Persisted Build / Fix Right Here guardrail toggles and target shape.
    pub rails: RailsConfig,
    /// Whether this store was loaded from an existing valid `canvas.json` on disk.
    pub loaded_from_disk: bool,
    /// Zero-allocation lookup of indexes into `frames`.
    frame_index: FrameMap<usize>,
    /// Zero-allocation lookup of frames taken off the canvas.
    removed_index: FrameMap<()>,
}

impl CanvasStore {
    /// Loads `<data_dir>/canvas.json`. A missing file gives a clean default store without
    /// writing anything. A corrupt or oversized file is moved aside to `canvas.json.bad` so
    /// the next save never overwrites the only copy.
    pub fn load(data_dir: &Path) -> Self {
        let path = data_dir.join("canvas.json");
        let mut store = Self {
            path: path.clone(),
            options: CanvasOptions::default(),
            places: Places::default(),
            camera: Camera::default(),
            frames: Vec::new(),
            removed: Vec::new(),
            selected: None,
            selection: Vec::new(),
            rails: RailsConfig::default(),
            loaded_from_disk: false,
            apps: Vec::new(),
            current: None,
            shared: CanvasScene::default(),
            frame_index: FrameMap::default(),
            removed_index: FrameMap::default(),
        };
        if !path.exists() {
            return store;
        }
        let too_big = std::fs::metadata(&path).is_ok_and(|m| m.len() > MAX_CANVAS_BYTES);
        let text = if too_big {
            None
        } else {
            std::fs::read_to_string(&path).ok()
        };
        let Some(text) = text else {
            if too_big {
                set_aside(&path, "is too large");
            }
            return store;
        };
        match serde_json::from_str::<CanvasFile>(&text) {
            Ok(file) => {
                store.camera = file.camera.sanitized();
                store.options = file.options;
                store.places = file.places;
                for view in &mut store.places.views {
                    view.camera = view.camera.sanitized();
                }
                let mut seen = HashSet::new();
                for mut f in file.frames {
                    let key = f.key();
                    if !seen.insert(key.clone()) {
                        continue;
                    }
                    if !f.x.is_finite() {
                        f.x = SLOT_ORIGIN_X;
                    }
                    if !f.y.is_finite() {
                        f.y = SLOT_ORIGIN_Y;
                    }
                    f.preset = if file.version < 2 && f.preset == Preset::Medium {
                        Preset::for_target(f.release_target)
                    } else { f.preset.normalized_fixed() };
                    if !f.scale.is_finite() || f.scale <= 0.0 || f.scale > 4.0 {
                        f.scale = 1.0;
                    }
                    // Older canvases always wrote the default 1×, even when never chosen.
                    f.scale_locked |= f.scale != 1.0;
                    store.frame_index.insert(&key, store.frames.len());
                    store.frames.push(f);
                }
                for key in file.removed {
                    if store.removed_index.insert(&key, ()) {
                        store.removed.push(key);
                    }
                }
                store.selected = file.selected;
                store.selection = file.selection;
                store.normalize_selection();
                let mut ids = HashSet::new();
                for mut app in file.apps {
                    // A canvas nothing was built on is not worth coming back to.
                    if app.is_blank() || !ids.insert(app.id.clone()) {
                        continue;
                    }
                    app.scene.sanitize();
                    store.apps.push(app);
                }
                store.show(file.current.as_deref());
                store.rails = file.rails;
                if file.version < 2 && store.rails == (RailsConfig {target_shape: TargetShape::Module, ..RailsConfig::default()}) {
                    store.rails.target_shape = TargetShape::Sandbox;
                }
                store.loaded_from_disk = true;
            }
            Err(err) => set_aside(&path, &format!("did not parse ({err})")),
        }
        store
    }

    /// Writes the store atomically (`canvas.json.tmp` then rename), creating parent dirs.
    pub fn save(&self) -> io::Result<()> {
        let dir = self.path.parent().ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::InvalidInput,
                "canvas store path has no parent",
            )
        })?;
        std::fs::create_dir_all(dir)?;
        let mut apps = self.apps.clone();
        let scene = match &self.current {
            Some(id) => {
                if let Some(app) = apps.iter_mut().find(|a| &a.id == id) {
                    app.scene = self.scene();
                }
                self.shared.clone()
            }
            None => self.scene(),
        };
        let body = serde_json::to_vec_pretty(&CanvasFile {
            version: CANVAS_VERSION,
            options: self.options,
            places: scene.places,
            camera: scene.camera.sanitized(),
            frames: self.frames.clone(),
            removed: self.removed.clone(),
            selected: scene.selected,
            selection: scene.selection,
            rails: self.rails,
            apps,
            current: self.current.clone(),
        })
        .map_err(io::Error::other)?;
        let tmp = self.path.with_extension("json.tmp");
        std::fs::write(&tmp, body)?;
        std::fs::rename(&tmp, &self.path).inspect_err(|_| {
            let _ = std::fs::remove_file(&tmp);
        })
    }

    /// Clears the selection of every canvas and the camera of the one being shown. A selection
    /// from an earlier session must not start a worker.
    pub fn forget_selections(&mut self) {
        self.clear_selection();
        self.camera = Camera::default();
        let kept = std::iter::once(&mut self.shared);
        for scene in kept.chain(self.apps.iter_mut().map(|a| &mut a.scene)) {
            scene.selected = None;
            scene.selection.clear();
        }
    }

    /// Returns what the canvas being shown shows.
    fn scene(&self) -> CanvasScene {
        CanvasScene {
            camera: self.camera.sanitized(),
            selected: self.selected.clone(),
            selection: self.selection_keys(),
            places: self.places.clone(),
        }
    }

    /// Shows app canvas `id`, or the shared canvas for `None` or an unknown id. The canvas being
    /// left keeps its camera, selection and named places.
    pub fn show(&mut self, id: Option<&str>) {
        let id = id.filter(|id| self.apps.iter().any(|a| a.id == *id));
        if self.current.as_deref() == id {
            return;
        }
        let left = self.scene();
        match self.current.take() {
            Some(old) => {
                if let Some(app) = self.apps.iter_mut().find(|a| a.id == old) {
                    app.scene = left;
                }
            }
            None => self.shared = left,
        }
        let next = match id {
            Some(id) => {
                self.current = Some(id.to_owned());
                self.current_app()
                    .map(|a| a.scene.clone())
                    .unwrap_or_default()
            }
            None => self.shared.clone(),
        };
        self.camera = next.camera;
        self.places = next.places;
        self.replace_selection(next.selection, next.selected);
    }

    /// Returns the app canvas being shown, or `None` on the shared canvas.
    pub fn current_app(&self) -> Option<&AppCanvas> {
        let id = self.current.as_deref()?;
        self.app(id)
    }

    /// Returns the app canvas with `id`.
    pub fn app(&self, id: &str) -> Option<&AppCanvas> {
        self.apps.iter().find(|a| a.id == id)
    }

    /// Returns the app canvas with `id` for changing.
    pub fn app_mut(&mut self, id: &str) -> Option<&mut AppCanvas> {
        self.apps.iter_mut().find(|a| a.id == id)
    }

    /// Returns the canvas that belongs to `package` in `workspace`, or `None` when it sits on
    /// the shared canvas.
    pub fn app_of(&self, workspace: &Path, package: &str) -> Option<&AppCanvas> {
        self.apps.iter().find(|a| a.holds(workspace, package))
    }

    /// Returns whether frames of `package` belong on the canvas being shown.
    pub fn shows(&self, workspace: &Path, package: &str) -> bool {
        match self.current_app() {
            Some(app) => app.holds(workspace, package),
            None => self.app_of(workspace, package).is_none(),
        }
    }

    /// Adds an empty app canvas called `name` and returns its id. It is not shown yet.
    pub fn add_app(&mut self, name: impl Into<String>) -> String {
        let id = (1..)
            .map(|n| format!("app-{n}"))
            .find(|id| self.app(id).is_none())
            .unwrap_or_default();
        self.apps.push(AppCanvas {
            id: id.clone(),
            name: name.into(),
            workspace: None,
            package: None,
            scene: CanvasScene::default(),
            design_system: None,
            release_target: None,
            thread: None,
            existing: Vec::new(),
        });
        id
    }

    /// Forgets app canvas `id`, showing the shared canvas if it was shown. Its frames keep
    /// their places.
    pub fn drop_app(&mut self, id: &str) {
        if self.current.as_deref() == Some(id) {
            self.show(None);
        }
        self.apps.retain(|a| a.id != id);
    }

    /// Returns whether a frame was taken off the canvas without cloning.
    #[inline]
    pub fn is_removed_parts(&self, workspace: &Path, package: &str, view: Option<&str>) -> bool {
        self.removed_index.get(workspace, package, view).is_some()
    }

    /// Returns whether `key` was taken off the canvas.
    #[inline]
    pub fn is_removed(&self, key: &AppKey) -> bool {
        self.is_removed_parts(&key.workspace, &key.package, key.view.as_deref())
    }

    /// Returns a stored frame record without cloning a key.
    #[inline]
    pub fn frame_by_parts(
        &self,
        workspace: &Path,
        package: &str,
        view: Option<&str>,
    ) -> Option<&FrameRecord> {
        let &idx = self.frame_index.get(workspace, package, view)?;
        self.frames.get(idx)
    }

    /// Returns the stored frame record for `key`, if any.
    #[inline]
    pub fn frame(&self, key: &AppKey) -> Option<&FrameRecord> {
        self.frame_by_parts(&key.workspace, &key.package, key.view.as_deref())
    }

    /// Returns the current multi-select set, falling back to the primary selection.
    pub fn selection_keys(&self) -> Vec<AppKey> {
        if !self.selection.is_empty() {
            self.selection.clone()
        } else if let Some(selected) = &self.selected {
            vec![selected.clone()]
        } else {
            Vec::new()
        }
    }

    /// Returns whether `key` is in the current canvas selection.
    pub fn is_in_selection(&self, key: &AppKey) -> bool {
        self.selection.iter().any(|k| k == key)
            || (self.selection.is_empty() && self.selected.as_ref() == Some(key))
    }

    /// Keeps `selected` and `selection` consistent after load or a direct field write.
    pub fn normalize_selection(&mut self) {
        let removed = self.removed.clone();
        self.selection.retain(|k| !removed.iter().any(|r| r == k));
        let mut seen = HashSet::new();
        self.selection.retain(|k| seen.insert(k.clone()));
        if let Some(sel) = self.selected.clone() {
            if self.is_removed(&sel) {
                self.selected = self.selection.last().cloned();
            } else if !self.selection.iter().any(|k| k == &sel) {
                self.selection.push(sel);
            }
        } else {
            self.selected = self.selection.last().cloned();
        }
    }

    /// Replaces the selection with `key` as the only selected app.
    pub fn select_only(&mut self, key: AppKey) {
        self.selected = Some(key.clone());
        self.selection = vec![key];
    }

    /// Clears every selected app.
    pub fn clear_selection(&mut self) {
        self.selected = None;
        self.selection.clear();
    }

    /// Makes `key` the primary selection without dropping the rest of the set.
    pub fn set_primary(&mut self, key: AppKey) {
        if !self.selection.iter().any(|k| k == &key) {
            self.selection.push(key.clone());
        }
        self.selected = Some(key);
    }

    /// Adds or removes `key` from the selection. The toggled-on app becomes primary.
    pub fn toggle_selection(&mut self, key: AppKey) {
        self.normalize_selection();
        if self.is_in_selection(&key) {
            self.selection.retain(|k| k != &key);
            if self.selected.as_ref() == Some(&key) {
                self.selected = self.selection.last().cloned();
            }
        } else {
            self.selection.push(key.clone());
            self.selected = Some(key);
        }
    }

    /// Replaces the selection with `keys`. `primary` becomes the live frame when present.
    pub fn replace_selection(&mut self, keys: Vec<AppKey>, primary: Option<AppKey>) {
        self.selection = keys;
        self.selected = primary.or_else(|| self.selection.last().cloned());
        self.normalize_selection();
    }

    /// Captures frame positions, removals, and selection for undo.
    pub fn layout_snapshot(&self) -> CanvasLayoutSnap {
        CanvasLayoutSnap {
            places: self.places.clone(),
            positions: self.frames.iter().map(|f| (f.key(), f.x, f.y)).collect(),
            removed: self.removed.clone(),
            selected: self.selected.clone(),
            selection: self.selection_keys(),
        }
    }

    /// Restores a layout snapshot taken by [`Self::layout_snapshot`].
    pub fn restore_layout(&mut self, snap: &CanvasLayoutSnap) {
        self.places = snap.places.clone();
        self.removed = snap.removed.clone();
        self.removed_index = FrameMap::default();
        for key in &self.removed {
            self.removed_index.insert(key, ());
        }
        for (key, x, y) in &snap.positions {
            if let Some(frame) = self.frame_mut(key) {
                frame.x = *x;
                frame.y = *y;
            }
        }
        self.selected = snap.selected.clone();
        self.selection = snap.selection.clone();
        self.normalize_selection();
    }

    /// Returns a mutable reference to the stored frame record for `key`, if any.
    #[inline]
    pub fn frame_mut(&mut self, key: &AppKey) -> Option<&mut FrameRecord> {
        let &idx = self
            .frame_index
            .get(&key.workspace, &key.package, key.view.as_deref())?;
        self.frames.get_mut(idx)
    }

    /// Returns canvas rectangles of all frames that share a canvas with `package` and were not
    /// taken off it.
    fn rects_beside(&self, workspace: &Path, package: &str) -> Vec<CanvasRect> {
        let app = self.app_of(workspace, package);
        self.frames
            .iter()
            .filter(|f| match app {
                Some(app) => app.holds(&f.workspace, &f.package),
                None => self.app_of(&f.workspace, &f.package).is_none(),
            })
            .filter(|f| !self.is_removed_parts(&f.workspace, &f.package, f.view.as_deref()))
            .map(FrameRecord::canvas_rect)
            .collect()
    }

    /// Ensures `key` has a frame record, auto-placing it in a free slot when new. Returns
    /// whether a new record was added. Does not save.
    pub fn ensure_frame(
        &mut self,
        key: &AppKey,
        default_preset: Preset,
        default_scale: f32,
    ) -> bool {
        if self.frame(key).is_some() {
            return false;
        }
        let preset = default_preset.normalized_fixed();
        let scale = if default_scale.is_finite() && default_scale > 0.0 && default_scale <= 4.0 {
            default_scale
        } else {
            1.0
        };
        let existing = self.rects_beside(&key.workspace, &key.package);
        let (x, y) = place_free_slot(&existing, frame_canvas_size(preset));
        self.frame_index.insert(key, self.frames.len());
        self.frames.push(FrameRecord {
            view: key.view.clone(),
            design_system: None,
            release_target: None,
            workspace: key.workspace.clone(),
            package: key.package.clone(),
            x,
            y,
            preset,
            scale,
            scale_locked: scale != 1.0,
        });
        true
    }

    /// Lay out each disjoint group on a shelf, using actual logical sizes. A frame
    /// shared by several sections is placed once, in the first section that owns it.
    pub fn arrange_sections(&mut self) {
        let mut seen = HashSet::new();
        let mut groups: Vec<Vec<AppKey>> = self.places.sections.iter().map(|s| s.members.clone()).collect();
        groups.push(self.frames.iter().map(FrameRecord::key).collect());
        // Frames of another canvas have places of their own.
        for group in &mut groups {
            group.retain(|k| self.shows(&k.workspace, &k.package));
        }
        let mut top = SLOT_ORIGIN_Y;
        for group in groups {
            let keys: Vec<_> = group.into_iter().filter(|k| self.frame(k).is_some() && !self.is_removed(k) && seen.insert(k.clone())).collect();
            if keys.is_empty() {continue;}
            let columns = ((keys.len() as f32 * 1.6).sqrt().ceil() as usize).clamp(1,10);
            for row in keys.chunks(columns) {
                let mut x = SLOT_ORIGIN_X;
                let mut height = 0_f32;
                for key in row {
                    let frame = self.frame_mut(key).unwrap();
                    frame.x = x;
                    frame.y = top;
                    let rect = frame.canvas_rect();
                    x = snap_ceil(rect.right()+SLOT_GAP);
                    height = height.max(rect.h);
                }
                top = snap_ceil(top+height+SLOT_GAP);
            }
            top += 4.*SLOT_GAP;
        }
    }

    /// Places or moves `key` at snapped `(x, y)` with `preset` and `scale`, clearing any
    /// removed flag. Does not save.
    pub fn place_frame_at(
        &mut self,
        key: &AppKey,
        x: f32,
        y: f32,
        preset: Preset,
        scale: f32,
    ) {
        if self.removed_index.remove(key) {
            self.removed.retain(|k| k != key);
        }
        let (sx, sy) = snap_point(x, y);
        let preset = preset.normalized_fixed();
        let scale = if scale.is_finite() && scale > 0.0 && scale <= 4.0 {
            scale
        } else {
            1.0
        };
        if let Some(existing) = self.frame_mut(key) {
            existing.x = sx;
            existing.y = sy;
            existing.preset = preset;
            existing.scale = scale;
            existing.scale_locked = scale != 1.0;
        } else {
            self.frame_index.insert(key, self.frames.len());
            self.frames.push(FrameRecord {
                view: key.view.clone(),
                design_system: None,
                release_target: None,
                workspace: key.workspace.clone(),
                package: key.package.clone(),
                x: sx,
                y: sy,
                preset,
                scale,
                scale_locked: scale != 1.0,
            });
        }
    }

    /// Hides `key` from the canvas without touching files on disk. Keeps its saved position
    /// so restoring it puts it back where it was. Clears selection if `key` was selected.
    pub fn remove_from_canvas(&mut self, key: &AppKey) {
        if self.removed_index.insert(key, ()) {
            self.removed.push(key.clone());
        }
        self.selection.retain(|k| k != key);
        if self.selected.as_ref() == Some(key) {
            self.selected = self.selection.last().cloned();
        }
    }

    /// Puts a removed app back on the canvas, creating a free-slot frame if none was saved.
    pub fn restore_to_canvas(&mut self, key: &AppKey) {
        if self.removed_index.remove(key) {
            self.removed.retain(|k| k != key);
        }
        self.ensure_frame(key, Preset::Small, 1.0);
    }
}

fn set_aside(path: &Path, why: &str) {
    let bad = path.with_extension("json.bad");
    match std::fs::rename(path, &bad) {
        Ok(()) => eprintln!(
            "btv-app: workbench {} {why}; moved it to {}",
            path.display(),
            bad.display()
        ),
        Err(err) => eprintln!("btv-app: workbench {} {why}: {err}", path.display()),
    }
}

/// FNV-1a 64-bit hash used for deterministic cached frame filenames.
fn fnv1a_64(bytes: &[u8]) -> u64 {
    let mut h = 0xcbf2_9ce4_8422_2325u64;
    for &b in bytes {
        h ^= b as u64;
        h = h.wrapping_mul(0x0100_0000_01b3);
    }
    h
}

fn frame_cache_stem(cache_dir: &Path, key: &AppKey) -> PathBuf {
    let mut material = Vec::new();
    material.extend_from_slice(key.workspace.to_string_lossy().as_bytes());
    material.push(0);
    material.extend_from_slice(key.package.as_bytes());
    if let Some(view) = &key.view {
        material.push(0);
        material.extend_from_slice(view.as_bytes());
    }
    let hash = fnv1a_64(&material);
    let slug: String = key
        .slug()
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                c
            } else {
                '_'
            }
        })
        .take(32)
        .collect();
    let slug = if slug.is_empty() { "app" } else { &slug };
    let frames = if cache_dir.ends_with("frames") { cache_dir.to_path_buf() } else { cache_dir.join("frames") };
    frames.join(format!("{slug}-{hash:016x}"))
}

/// Returns the deterministic PNG path under `<cache_dir>/frames/` for `key`'s last picture.
pub fn frame_cache_path(cache_dir: &Path, key: &AppKey) -> PathBuf {
    frame_cache_stem(cache_dir, key).with_extension("png")
}

/// Returns the deterministic full-res QOI path under `<cache_dir>/frames/` for `key`.
pub fn frame_cache_qoi_path(cache_dir: &Path, key: &AppKey) -> PathBuf {
    frame_cache_stem(cache_dir, key).with_extension("qoi")
}

/// Returns the deterministic Tier 1 overview thumbnail QOI path under `<cache_dir>/frames/`.
pub fn frame_thumb_qoi_path(cache_dir: &Path, key: &AppKey) -> PathBuf {
    frame_cache_stem(cache_dir, key).with_extension("thumb.qoi")
}

/// Box-downscales a tightly packed RGBA8 buffer so its longest side is at most `max_side`.
/// Returns borrowed pixels untouched when the image already fits.
pub fn shrink_rgba(
    width: u32,
    height: u32,
    pixels: &[u8],
    max_side: u32,
) -> (u32, u32, Cow<'_, [u8]>) {
    let longest = width.max(height);
    if longest <= max_side || width == 0 || height == 0 || max_side == 0 {
        return (width, height, Cow::Borrowed(pixels));
    }
    let side = |v: u32| ((v as u64 * max_side as u64).div_ceil(longest as u64) as u32).max(1);
    let (nw, nh) = (side(width), side(height));
    let span = |i: u32, n: u32, from: u32| {
        let start = (i as u64 * from as u64 / n as u64) as usize;
        let end = (((i as u64 + 1) * from as u64 / n as u64) as usize).max(start + 1);
        start..end
    };
    let stride = width as usize * 4;
    let mut out = Vec::with_capacity(nw as usize * nh as usize * 4);
    for y in 0..nh {
        let rows = span(y, nh, height);
        for x in 0..nw {
            let cols = span(x, nw, width);
            let mut sum = [0u64; 4];
            for row in rows.clone() {
                let line = &pixels[row * stride + cols.start * 4..row * stride + cols.end * 4];
                for px in line.chunks_exact(4) {
                    for (s, &c) in sum.iter_mut().zip(px) {
                        *s += c as u64;
                    }
                }
            }
            let n = (rows.len() * cols.len()) as u64;
            out.extend(sum.iter().map(|s| ((s + n / 2) / n) as u8));
        }
    }
    (nw, nh, Cow::Owned(out))
}

fn write_atomic_cache_file(path: &Path, bytes: &[u8]) -> io::Result<()> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    static CACHE_TMP_SEQ: AtomicU64 = AtomicU64::new(0);
    let seq = CACHE_TMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let ext = path.extension().and_then(|e| e.to_str()).unwrap_or("bin");
    let tmp = path.with_extension(format!("{ext}.{seq}.tmp"));
    std::fs::write(&tmp, bytes)?;
    std::fs::rename(&tmp, path).inspect_err(|_| {
        let _ = std::fs::remove_file(&tmp);
    })
}

/// Atomically writes a shrunk RGBA frame PNG to `<cache_dir>/frames/`.
pub fn save_cached_png(
    cache_dir: &Path,
    key: &AppKey,
    width: u32,
    height: u32,
    rgba: &[u8],
) -> io::Result<PathBuf> {
    let expected = width as usize * height as usize * 4;
    if width == 0 || height == 0 || rgba.len() != expected {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "cached frame size does not match its pixels",
        ));
    }
    let path = frame_cache_path(cache_dir, key);
    let bytes = png::encode_rgba(width, height, rgba);
    write_atomic_cache_file(&path, &bytes)?;
    Ok(path)
}

/// Atomically writes both the Tier 2 full-res `.qoi` and Tier 1 `THUMB_MAX_SIDE` `.thumb.qoi`
/// under `<cache_dir>/frames/`, returning the overview thumbnail [`RgbaFrame`].
pub fn save_cached_qoi_tiers(
    cache_dir: &Path,
    key: &AppKey,
    width: u32,
    height: u32,
    rgba: &[u8],
) -> io::Result<RgbaFrame> {
    let expected = width as usize * height as usize * 4;
    if width == 0 || height == 0 || rgba.len() != expected {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "cached frame size does not match its pixels",
        ));
    }
    let full_bytes = qoi::encode_rgba(width, height, rgba);
    write_atomic_cache_file(&frame_cache_qoi_path(cache_dir, key), &full_bytes)?;

    let (tw, th, thumb_pixels) = shrink_rgba(width, height, rgba, THUMB_MAX_SIDE);
    let thumb_bytes = qoi::encode_rgba(tw, th, &thumb_pixels);
    write_atomic_cache_file(&frame_thumb_qoi_path(cache_dir, key), &thumb_bytes)?;

    // Drop superseded legacy PNG if present so the cache stays single-copy on disk.
    let legacy_png = frame_cache_path(cache_dir, key);
    if legacy_png.is_file() {
        let _ = std::fs::remove_file(legacy_png);
    }

    Ok(RgbaFrame {
        width: tw,
        height: th,
        scale: 1.0,
        pixels: thumb_pixels.into_owned().into(),
        seq: 0,
    })
}

fn read_qoi_frame(path: &Path) -> Option<RgbaFrame> {
    let meta = std::fs::metadata(path).ok()?;
    if meta.len() == 0 || meta.len() > MAX_CACHED_PNG_BYTES {
        return None;
    }
    let bytes = std::fs::read(path).ok()?;
    let (width, height, pixels) = qoi::decode_rgba(&bytes).ok()?;
    Some(RgbaFrame {
        width,
        height,
        scale: 1.0,
        pixels: pixels.into(),
        seq: 0,
    })
}

pub(crate) fn read_png_frame(path: &Path) -> Option<RgbaFrame> {
    let meta = std::fs::metadata(path).ok()?;
    if meta.len() == 0 || meta.len() > MAX_CACHED_PNG_BYTES {
        return None;
    }
    let bytes = std::fs::read(path).ok()?;
    let (width, height, pixels) = png::decode_rgba(&bytes).ok()?;
    Some(RgbaFrame {
        width,
        height,
        scale: 1.0,
        pixels: pixels.into(),
        seq: 0,
    })
}

/// Loads `key`'s Tier 1 overview thumbnail (`<= THUMB_MAX_SIDE`) from `<cache_dir>/frames/`.
/// Fast path reads `.thumb.qoi`; otherwise migrates `.qoi` or legacy `.png` to `.thumb.qoi`
/// (and `.qoi`) on disk so subsequent startups skip PNG decode completely.
pub fn load_cached_thumb(cache_dir: &Path, key: &AppKey) -> Option<RgbaFrame> {
    let thumb_path = frame_thumb_qoi_path(cache_dir, key);
    if let Some(frame) = read_qoi_frame(&thumb_path) {
        return Some(frame);
    }
    let qoi_path = frame_cache_qoi_path(cache_dir, key);
    if let Some(full) = read_qoi_frame(&qoi_path) {
        let (tw, th, thumb_pixels) =
            shrink_rgba(full.width, full.height, &full.pixels, THUMB_MAX_SIDE);
        let thumb_bytes = qoi::encode_rgba(tw, th, &thumb_pixels);
        let _ = write_atomic_cache_file(&thumb_path, &thumb_bytes);
        return Some(RgbaFrame {
            width: tw,
            height: th,
            scale: 1.0,
            pixels: thumb_pixels.into_owned().into(),
            seq: 0,
        });
    }
    let png_path = frame_cache_path(cache_dir, key);
    let legacy = read_png_frame(&png_path)?;
    // Migrate legacy PNG into 2-tier QOI so future loads hit the 20 µs `.thumb.qoi` fast path.
    if let Ok(thumb) =
        save_cached_qoi_tiers(cache_dir, key, legacy.width, legacy.height, &legacy.pixels)
    {
        return Some(thumb);
    }
    let (tw, th, thumb_pixels) =
        shrink_rgba(legacy.width, legacy.height, &legacy.pixels, THUMB_MAX_SIDE);
    Some(RgbaFrame {
        width: tw,
        height: th,
        scale: 1.0,
        pixels: thumb_pixels.into_owned().into(),
        seq: 0,
    })
}

/// Loads `key`'s Tier 2 full-res cached picture from `<cache_dir>/frames/` (preferring `.qoi`,
/// falling back to legacy `.png`), returning `None` if absent or unreadable.
pub fn load_cached_frame(cache_dir: &Path, key: &AppKey) -> Option<RgbaFrame> {
    if let Some(frame) = read_qoi_frame(&frame_cache_qoi_path(cache_dir, key)) {
        return Some(frame);
    }
    read_png_frame(&frame_cache_path(cache_dir, key))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::workbench::project::Tier;

    fn temp(label: &str) -> PathBuf {
        let dir =
            std::env::temp_dir().join(format!("btv-wb-canvas-{label}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("temp dir");
        dir
    }

    fn target(pkg: &str, hostable: bool) -> Target {
        Target {
            package: pkg.to_owned(),
            manifest: PathBuf::from(format!("/ws/{pkg}/Cargo.toml")),
            lib_name: pkg.replace('-', "_"),
            tier: Tier::Module,
            ok_dir: Some(PathBuf::from("/ok")),
            ok_has_host: hostable,
            view: None,
        }
    }

    #[test]
    fn panel_sizes_migrate_once_and_only_follow_the_app_when_requested() {
        let dir = tempfile::tempdir().unwrap();
        let mut store = CanvasStore::load(dir.path());
        let keys = ["panel","live","custom"].map(|name|AppKey::new("/ws", name));
        for (i,key) in keys.iter().enumerate() {
            store.ensure_frame(key,Preset::Medium,1.);
            store.frame_mut(key).unwrap().release_target = Some(ReleaseTarget::AudioPlugin {live_height:i==1});
        }
        let custom = Preset::custom(" 666 × 222 ").unwrap();
        assert_eq!(custom,Preset::Custom(666,222));
        for bad in ["x100","0x140","10x4097","40.1x10","100x100x1"] {
            assert!(Preset::custom(bad).is_none());
        }
        store.frame_mut(&keys[2]).unwrap().preset = custom;
        store.save().unwrap();
        let path = dir.path().join("canvas.json");
        let mut old:serde_json::Value=serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
        old["version"]=1.into();
        std::fs::write(&path,serde_json::to_vec(&old).unwrap()).unwrap();
        let mut migrated = CanvasStore::load(dir.path());
        for frame in &mut migrated.frames {frame.preset=frame.preset.resolve((784,436));}
        migrated.save().unwrap();
        let mut loaded = CanvasStore::load(dir.path());
        assert_eq!(loaded.frames.iter().map(|f|f.preset).collect::<Vec<_>>(),[Preset::App(784,436),Preset::Live(784),custom]);
        assert_eq!(loaded.frames[1].preset.fixed_dims(),(784,169));
        loaded.frames[0].preset=Preset::Medium;
        loaded.save().unwrap();
        assert_eq!(CanvasStore::load(dir.path()).frames[0].preset,Preset::Medium);
        assert_eq!(frame_cache_qoi_path(dir.path(),&keys[0]),frame_cache_qoi_path(&dir.path().join("frames"),&keys[0]));
    }

    #[test]
    fn arranging_shared_and_loose_frames_can_be_undone() {
        let dir = tempfile::tempdir().unwrap();
        let mut store = CanvasStore::load(dir.path());
        let keys = ["a","b","c","loose"].map(|name|AppKey::new("/ws",name));
        for key in &keys {store.place_frame_at(key,0.,0.,Preset::Hd,1.);}
        store.places.sections=vec![
            Section{name:"One".into(),members:keys[..2].to_vec()},
            Section{name:"Two".into(),members:keys[1..3].to_vec()}];
        let before=store.layout_snapshot();
        store.arrange_sections();
        let rects:Vec<_>=store.frames.iter().map(FrameRecord::canvas_rect).collect();
        assert_eq!(rects.len(),4);
        for (i,rect) in rects.iter().enumerate() {
            assert!(!rects[..i].iter().any(|r|rect.overlaps_with_gap(*r,0.)));
        }
        assert_eq!(rects[0].y,rects[1].y);
        assert!(rects[1].y < rects[2].y && rects[2].y < rects[3].y);
        store.restore_layout(&before);
        assert_eq!(store.layout_snapshot(),before);
    }

    #[test]
    fn camera_maps_and_zooms_keeping_pointer_fixed() {
        let mut cam = Camera {
            pan_x: 100.0,
            pan_y: -40.0,
            zoom: 1.0,
        };
        let pointer = (320.0, 210.0);
        let before = cam.screen_to_canvas(pointer);
        cam.zoom_about(pointer, 1.5);
        assert!((cam.zoom - 1.5).abs() < 1e-6);
        let after = cam.screen_to_canvas(pointer);
        assert!((before.0 - after.0).abs() < 1e-3 && (before.1 - after.1).abs() < 1e-3);

        // Clamps to [0.25, 2.0].
        cam.zoom_about(pointer, 100.0);
        assert_eq!(cam.zoom, MAX_ZOOM);
        cam.zoom_about(pointer, 0.001);
        assert_eq!(cam.zoom, MIN_ZOOM);
    }

    #[test]
    fn camera_fit_all_and_bring_into_view() {
        let mut cam = Camera::default();
        let rects = [
            frame_canvas_rect(0.0, 0.0, Preset::Small),
            frame_canvas_rect(1000.0, 600.0, Preset::Small),
        ];
        cam.fit_all(&rects, (800.0, 600.0), 48.0);
        assert!(cam.zoom >= MIN_ZOOM && cam.zoom <= 1.0);
        for r in &rects {
            let (x0, y0) = cam.canvas_to_screen((r.x, r.y));
            let (x1, y1) = cam.canvas_to_screen((r.right(), r.bottom()));
            assert!(x0 >= 46.0 && y0 >= 46.0 && x1 <= 754.0 && y1 <= 554.0);
        }

        // Bring an offscreen frame into view without changing zoom.
        let z = cam.zoom;
        let far = frame_canvas_rect(4000.0, 2000.0, Preset::Small);
        cam.bring_into_view(far, (800.0, 600.0), 48.0);
        assert_eq!(cam.zoom, z);
        let (cx, cy) = cam.canvas_to_screen((far.x + far.w * 0.5, far.y + far.h * 0.5));
        assert!((cx - 400.0).abs() <= 1.0 && (cy - 300.0).abs() <= 1.0);
    }

    #[test]
    fn snapping_rounds_to_8_units() {
        assert_eq!(snap(0.0), 0.0);
        assert_eq!(snap(3.9), 0.0);
        assert_eq!(snap(4.1), 8.0);
        assert_eq!(snap(-11.0), -8.0);
        assert_eq!(snap_point(13.0, 27.0), (16.0, 24.0));
        assert_eq!(snap_ceil(1.0), 8.0);
        assert_eq!(snap_ceil(16.0), 16.0);
    }

    #[test]
    fn free_slot_placement_flows_left_to_right_then_down_with_48_unit_gaps() {
        assert_eq!(ROW_WRAP_MAX_X, 1632.0);
        let size = frame_canvas_size(Preset::Small);
        let mut rects = Vec::new();
        for _ in 0..4 {
            let (x, y) = place_free_slot(&rects, size);
            let r = CanvasRect {
                x,
                y,
                w: size.0,
                h: size.1,
            };
            for prev in &rects {
                assert!(
                    !r.overlaps_with_gap(*prev, SLOT_GAP - 0.01),
                    "{r:?} collided with {prev:?}"
                );
            }
            rects.push(r);
        }
        // Frames 1–3 share row 1; frame 4 wraps onto row 2 at SLOT_ORIGIN_X.
        assert_eq!((rects[0].x, rects[0].y), (SLOT_ORIGIN_X, SLOT_ORIGIN_Y));
        assert_eq!((rects[1].x, rects[1].y), (576.0, SLOT_ORIGIN_Y));
        assert_eq!((rects[2].x, rects[2].y), (1104.0, SLOT_ORIGIN_Y));
        assert_eq!(rects[3].x, SLOT_ORIGIN_X);
        assert!(rects[3].y >= rects[0].bottom() + SLOT_GAP);
    }

    #[test]
    fn place_free_slot_arranges_medium_frames_in_two_columns() {
        let size = frame_canvas_size(Preset::Medium);
        let mut rects = Vec::new();
        for _ in 0..4 {
            let (x, y) = place_free_slot(&rects, size);
            rects.push(CanvasRect {
                x,
                y,
                w: size.0,
                h: size.1,
            });
        }
        assert_eq!(rects[0].x, SLOT_ORIGIN_X);
        assert_eq!(rects[0].y, SLOT_ORIGIN_Y);
        assert!(rects[1].x > rects[0].right());
        assert_eq!(rects[1].y, SLOT_ORIGIN_Y);
        assert_eq!(rects[2].x, SLOT_ORIGIN_X);
        assert!(rects[2].y > rects[0].bottom());
        assert!(rects[3].x > rects[2].right());
        assert_eq!(rects[3].y, rects[2].y);
    }

    #[test]
    fn nearest_free_spot_prefers_center_and_avoids_overlap() {
        let size = frame_canvas_size(Preset::Small);
        let empty = nearest_free_spot(&[], (500.0, 400.0), size);
        assert_eq!(
            empty,
            snap_point(500.0 - size.0 * 0.5, 400.0 - size.1 * 0.5)
        );

        let blocker = CanvasRect {
            x: empty.0,
            y: empty.1,
            w: size.0,
            h: size.1,
        };
        let next = nearest_free_spot(&[blocker], (500.0, 400.0), size);
        let placed = CanvasRect {
            x: next.0,
            y: next.1,
            w: size.0,
            h: size.1,
        };
        assert!(!placed.overlaps_with_gap(blocker, SLOT_GAP - 0.01));
    }

    #[test]
    fn hit_testing_prioritises_selected_frame_and_distinguishes_title_bar_content_and_ghost() {
        let cam = Camera::default();
        let a = FrameRecord {
            design_system: None,
            release_target: None,
            workspace: PathBuf::from("/ws"),
            package: "alpha".into(),
            view: None,
            x: 48.0,
            y: 48.0,
            preset: Preset::Small,
            scale: 1.0,
            scale_locked: false,
        };
        // Overlaps alpha intentionally.
        let b = FrameRecord {
            design_system: None,
            release_target: None,
            workspace: PathBuf::from("/ws"),
            package: "beta".into(),
            view: None,
            x: 80.0,
            y: 48.0,
            preset: Preset::Small,
            scale: 1.0,
            scale_locked: false,
        };
        let frames = [&a, &b];
        // When alpha is selected, hitting the overlap picks alpha.
        assert_eq!(
            hit_test((100.0, 60.0), &frames, Some(&a.key()), None, cam),
            CanvasHit::TitleBar(a.key())
        );
        assert_eq!(
            hit_test((100.0, 120.0), &frames, Some(&a.key()), None, cam),
            CanvasHit::Content(a.key())
        );
        // With nothing selected, beta (later in draw order) wins.
        assert_eq!(
            hit_test((100.0, 120.0), &frames, None, None, cam),
            CanvasHit::Content(b.key())
        );
        // Ghost hit and empty background hit.
        assert_eq!(
            hit_test((700.0, 100.0), &frames, None, Some((640.0, 48.0)), cam),
            CanvasHit::Ghost
        );
        assert_eq!(
            hit_test((10.0, 10.0), &frames, None, Some((640.0, 48.0)), cam),
            CanvasHit::Empty
        );
    }

    #[test]
    fn marquee_selects_intersecting_frames_and_selection_round_trips() {
        let cam = Camera::default();
        let a = FrameRecord {
            design_system: None,
            release_target: None,
            workspace: PathBuf::from("/ws"),
            package: "alpha".into(),
            view: None,
            x: 48.0,
            y: 48.0,
            preset: Preset::Small,
            scale: 1.0,
            scale_locked: false,
        };
        let b = FrameRecord {
            design_system: None,
            release_target: None,
            workspace: PathBuf::from("/ws"),
            package: "beta".into(),
            view: None,
            x: 576.0,
            y: 48.0,
            preset: Preset::Small,
            scale: 1.0,
            scale_locked: false,
        };
        let frames = [&a, &b];
        let both = marquee_screen_rect((40.0, 40.0), (1100.0, 400.0));
        assert_eq!(
            frames_in_marquee(&frames, cam, both),
            vec![a.key(), b.key()]
        );
        let only_a = marquee_screen_rect((40.0, 40.0), (200.0, 200.0));
        assert_eq!(frames_in_marquee(&frames, cam, only_a), vec![a.key()]);
        assert!(frames_in_marquee(
            &frames,
            cam,
            marquee_screen_rect((10.0, 10.0), (10.0, 80.0))
        )
        .is_empty());

        let moving = [CanvasRect {
            x: 50.0,
            y: 48.0,
            w: 480.0,
            h: 308.0,
        }];
        let others = [CanvasRect {
            x: 48.0,
            y: 400.0,
            w: 480.0,
            h: 308.0,
        }];
        let (dx, dy, guides) = align_moving_rects(&moving, &others, 6.0);
        assert_eq!((dx, dy), (-2.0, 0.0));
        assert!(guides
            .iter()
            .any(|g| g.vertical && (g.canvas - 48.0).abs() < 0.01));

        let dir = temp("selection");
        let mut store = CanvasStore::load(&dir);
        store.place_frame_at(&a.key(), a.x, a.y, a.preset, a.scale);
        store.place_frame_at(&b.key(), b.x, b.y, b.preset, b.scale);
        store.replace_selection(vec![a.key(), b.key()], Some(b.key()));
        store.toggle_selection(a.key());
        assert_eq!(store.selection, vec![b.key()]);
        assert_eq!(store.selected, Some(b.key()));
        store.toggle_selection(a.key());
        store.save().expect("save");
        let loaded = CanvasStore::load(&dir);
        assert_eq!(loaded.selected, Some(a.key()));
        assert_eq!(loaded.selection, vec![b.key(), a.key()]);

        std::fs::write(
            dir.join("canvas.json"),
            r#"{"version":1,"frames":[],"selected":{"workspace":"/ws","package":"alpha"}}"#,
        )
        .expect("legacy");
        let legacy = CanvasStore::load(&dir);
        assert_eq!(
            legacy.selected.as_ref().map(|k| k.package.as_str()),
            Some("alpha")
        );
        assert_eq!(legacy.selection.len(), 1);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn screen_to_module_maps_zoomed_frame_and_clamps_only_when_captured() {
        let cam = Camera {
            pan_x: 100.0,
            pan_y: 50.0,
            zoom: 0.5,
        };
        let rects = frame_screen_rects(200.0, 100.0, Preset::Small, cam);
        // Content origin is (100 + 200*0.5, 50 + 128*0.5) = (200, 114), size = (240, 140).
        let center = (
            rects.content.x + rects.content.w * 0.5,
            rects.content.y + rects.content.h * 0.5,
        );
        let mapped = screen_to_module(center, rects.content, (480.0, 280.0), false).unwrap();
        assert!((mapped.0 - 240.0).abs() < 1e-3 && (mapped.1 - 140.0).abs() < 1e-3);
        assert_eq!(
            screen_to_module((0.0, 0.0), rects.content, (480.0, 280.0), false),
            None
        );
        assert_eq!(
            screen_to_module((0.0, 0.0), rects.content, (480.0, 280.0), true),
            Some((0.0, 0.0))
        );
    }

    #[test]
    fn pair_new_package_picks_first_hostable_package_not_present_before() {
        let targets = vec![
            target("alpha", true),
            target("broken", false),
            target("synth-pad", true),
            target("meter", true),
        ];
        let existing: HashSet<String> = ["alpha".to_owned()].into_iter().collect();
        let d = Discovery {
            targets,
            ..Default::default()
        };
        let paired = pair_new_package(&d, &existing).expect("paired");
        assert_eq!(paired, "synth-pad");

        let all: HashSet<String> = ["alpha", "synth-pad", "meter"]
            .into_iter()
            .map(str::to_owned)
            .collect();
        assert!(pair_new_package(&d, &all).is_none());
    }

    #[test]
    fn legacy_default_scale_follows_display_and_non_default_stays_fixed() {
        let dir = temp("legacy-scale");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(
            dir.join("canvas.json"),
            r#"{"version":1,"frames":[
                {"workspace":"/ws","package":"a","x":0,"y":0,"scale":1.0},
                {"workspace":"/ws","package":"b","x":0,"y":0,"scale":1.5}
            ]}"#,
        )
        .unwrap();
        let store = CanvasStore::load(&dir);
        assert_eq!(store.frames[0].preview_scale(2.0), 2.0);
        assert_eq!(store.frames[1].preview_scale(2.0), 1.5);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn canvas_store_round_trips_and_sets_corrupt_files_aside() {
        let dir = temp("store");
        // Missing file loads clean without creating canvas.json.
        let mut store = CanvasStore::load(&dir);
        assert!(!dir.join("canvas.json").exists());
        assert!(!store.loaded_from_disk);
        assert_eq!(store.camera, Camera::default());

        let k1 = AppKey::new("/ws", "drum-grid");
        let k2 = AppKey::new("/ws", "meter");
        store.camera = Camera {
            pan_x: -120.0,
            pan_y: 64.0,
            zoom: 0.75,
        };
        store.place_frame_at(&k1, 50.0, 100.0, Preset::Medium, 1.5);
        store.ensure_frame(&k2, Preset::Fit, 2.0);
        store.remove_from_canvas(&k2);
        store.selected = Some(k1.clone());
        store.save().expect("save");

        let loaded = CanvasStore::load(&dir);
        assert!(loaded.loaded_from_disk);
        assert_eq!(loaded.camera, store.camera);
        assert_eq!(loaded.frames.len(), 2);
        // k1 was snapped to 8 units; k2 normalized Fit -> Small.
        assert_eq!((loaded.frames[0].x, loaded.frames[0].y), (48.0, 104.0));
        assert_eq!(loaded.frames[0].preset, Preset::Medium);
        assert_eq!(loaded.frames[1].preset, Preset::Small);
        assert!(loaded.is_removed(&k2));
        assert_eq!(loaded.selected, Some(k1));

        // Corrupt JSON is moved aside to canvas.json.bad.
        std::fs::write(dir.join("canvas.json"), "{corrupt").expect("corrupt");
        let recovered = CanvasStore::load(&dir);
        assert!(!recovered.loaded_from_disk);
        assert!(recovered.frames.is_empty());
        assert!(dir.join("canvas.json.bad").is_file());
        assert!(!dir.join("canvas.json").exists());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn app_canvases_keep_their_own_camera_and_selection() {
        let dir = temp("app-canvases");
        // A file from before apps had canvases loads as the shared canvas, and saves unchanged.
        std::fs::write(
            dir.join("canvas.json"),
            r#"{"version":1,"camera":{"pan_x":8.0,"pan_y":0.0,"zoom":0.5},
                "frames":[{"workspace":"/ws","package":"meter","x":48.0,"y":48.0}],
                "selected":{"workspace":"/ws","package":"meter"}}"#,
        )
        .expect("old file");
        let mut store = CanvasStore::load(&dir);
        assert!(store.loaded_from_disk && store.apps.is_empty());
        assert!(store.current_app().is_none());
        let meter = AppKey::new("/ws", "meter");
        assert_eq!(store.selected, Some(meter.clone()));
        store.save().expect("save");
        let text = std::fs::read_to_string(dir.join("canvas.json")).expect("read");
        assert!(!text.contains("\"apps\"") && !text.contains("\"view\":"), "{text}");

        let id = store.add_app("Rehearsal player");
        let app = store.app_mut(&id).expect("app");
        app.workspace = Some("/ws".into());
        app.package = Some("rehearsal".into());
        assert!(!store.shows(Path::new("/ws"), "rehearsal"), "not on the shared canvas");
        store.show(Some(&id));
        assert_eq!(store.selected, None);
        assert!(store.shows(Path::new("/ws"), "rehearsal"));
        assert!(!store.shows(Path::new("/ws"), "meter"));
        let view = AppKey::of_view("/ws", "rehearsal", "setlist");
        store.place_frame_at(&view, 0.0, 0.0, Preset::Medium, 1.0);
        store.select_only(view.clone());
        store.camera.zoom = 1.5;
        store.places.views.push(SavedView {
            name: "Up close".into(),
            camera: store.camera,
        });
        store.save().expect("save");

        let mut loaded = CanvasStore::load(&dir);
        assert_eq!(loaded.current_app().map(|a| a.id.as_str()), Some(id.as_str()));
        assert_eq!((loaded.camera.zoom, loaded.selected.clone()), (1.5, Some(view.clone())));
        assert_eq!((loaded.selection_keys(), loaded.places.views.len()), (vec![view.clone()], 1));
        loaded.show(None);
        assert_eq!((loaded.camera.zoom, loaded.selected.clone()), (0.5, Some(meter.clone())));
        assert_eq!((loaded.selection_keys(), loaded.places.views.len()), (vec![meter.clone()], 0));

        // Arranging one canvas leaves the frames of the others where they are.
        let at = |s: &CanvasStore, k: &AppKey| s.frame(k).map(|f| (f.x, f.y));
        loaded.frame_mut(&meter).expect("frame").x = 900.0;
        let before = at(&loaded, &view);
        loaded.arrange_sections();
        assert_eq!(at(&loaded, &view), before);
        assert_eq!(at(&loaded, &meter), Some((SLOT_ORIGIN_X, SLOT_ORIGIN_Y)));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn cached_frame_png_round_trips_under_cache_dir() {
        let dir = temp("cache-frame");
        let key = AppKey::new("/ws/ok-modules", "synth-pad");
        let pixels: Vec<u8> = (0..8 * 6 * 4).map(|i| (i * 11 % 256) as u8).collect();
        let path = save_cached_png(&dir, &key, 8, 6, &pixels).expect("save png");
        assert!(path.starts_with(dir.join("frames")));
        let loaded = load_cached_frame(&dir, &key).expect("load frame");
        assert_eq!((loaded.width, loaded.height), (8, 6));
        assert_eq!(&loaded.pixels[..], &pixels[..]);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn rails_config_persists_in_canvas_json_and_defaults_all_rails() {
        let dir = temp("rails-persist");
        let mut store = CanvasStore::load(&dir);
        assert_eq!(store.rails.enabled_count(), RailsConfig::TOTAL);
        assert!(store.rails.beam_node_bus);
        assert!(store.rails.minimal_text_style);
        assert_eq!(store.rails.target_shape, TargetShape::Sandbox);

        store.rails.offline_only = false;
        store.rails.beam_node_bus = true;
        store.rails.target_shape = TargetShape::Sandbox;
        assert_eq!(store.rails.enabled_count(), RailsConfig::TOTAL - 1);
        store.save().expect("save");

        let reloaded = CanvasStore::load(&dir);
        assert_eq!(reloaded.rails, store.rails);
        assert!(!reloaded.rails.offline_only);
        assert!(reloaded.rails.beam_node_bus);
        assert!(reloaded.rails.minimal_text_style);
        assert_eq!(reloaded.rails.target_shape, TargetShape::Sandbox);

        let block = reloaded.rails.agents_md_block();
        assert!(block.contains("Minimal text & no corner labels rail"));
        assert!(block.contains("BEAM/Nerves Node Bus Contract"));
        assert!(block.contains("{:packet, 4}"));
        assert!(block.contains("Target shape (`sandbox`)"));
        assert!(block.contains("pub fn create_app(app: &mut App)"));
        assert!(!block.contains("gedk_module"));

        // Ghost hit-test covers the full Preset::Medium (800×600) ghost area.
        let ghost_hit = hit_test(
            (700.0, 500.0),
            &[],
            None,
            Some((0.0, 0.0)),
            Camera::default(),
        );
        assert_eq!(ghost_hit, CanvasHit::Ghost);

        // Legacy canvas.json without `rails` field defaults cleanly to all rails enabled.
        std::fs::write(dir.join("canvas.json"), r#"{"version":1,"frames":[]}"#).expect("legacy");
        let legacy = CanvasStore::load(&dir);
        assert_eq!(legacy.rails, RailsConfig::default());
        assert_eq!(legacy.rails.enabled_count(), RailsConfig::TOTAL);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn cached_qoi_tiers_downscale_overview_and_migrate_legacy_png() {
        let dir = temp("qoi-tiers");
        let key = AppKey::new("/ws/play-store", "ps-radar");
        let pixels = vec![0x33u8; 320 * 240 * 4];

        // 1. Legacy PNG migrates cleanly on load_cached_thumb into .qoi + .thumb.qoi.
        let png_path = save_cached_png(&dir, &key, 320, 240, &pixels).expect("save legacy png");
        assert!(png_path.is_file());

        let thumb = load_cached_thumb(&dir, &key).expect("migrate thumb");
        assert_eq!((thumb.width, thumb.height), (160, 120));
        assert!(frame_cache_qoi_path(&dir, &key).is_file());
        assert!(frame_thumb_qoi_path(&dir, &key).is_file());
        assert!(
            !png_path.exists(),
            "legacy PNG should be removed after migration"
        );

        // 2. Subsequent full-res load reads lossless QOI at full 320x240.
        let full = load_cached_frame(&dir, &key).expect("load full qoi");
        assert_eq!((full.width, full.height), (320, 240));
        assert_eq!(full.pixels.len(), pixels.len());
        assert_eq!(&full.pixels[..], &pixels[..]);

        // 3. Direct 2-tier save writes both files cleanly.
        let thumb2 = save_cached_qoi_tiers(&dir, &key, 320, 240, &pixels).expect("save tiers");
        assert_eq!((thumb2.width, thumb2.height), (160, 120));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn release_target_deserializes_legacy_standard_field() {
        let off: ReleaseTarget =
            serde_json::from_str(r#"{"kind":"audio_plugin","standard":true,"live_height":false}"#)
                .expect("legacy audio_plugin with live_height false");
        assert_eq!(
            off,
            ReleaseTarget::AudioPlugin { live_height: false }
        );

        let on: ReleaseTarget =
            serde_json::from_str(r#"{"kind":"audio_plugin","standard":true,"live_height":true}"#)
                .expect("legacy audio_plugin with live_height true");
        assert_eq!(on, ReleaseTarget::AudioPlugin { live_height: true });

        let bare: ReleaseTarget =
            serde_json::from_str(r#"{"kind":"audio_plugin"}"#).expect("audio_plugin default");
        assert_eq!(
            bare,
            ReleaseTarget::AudioPlugin { live_height: false }
        );
    }

    #[test]
    fn desktop_release_target_keeps_its_platform_and_reads_old_frames_as_linux() {
        let legacy: ReleaseTarget =
            serde_json::from_str(r#"{"kind":"desktop_app"}"#).expect("legacy desktop_app");
        assert_eq!(legacy, ReleaseTarget::DesktopApp { platform: DesktopPlatform::Linux });
        for (platform, name) in [
            (DesktopPlatform::Linux, "linux"),
            (DesktopPlatform::MacOs, "macos"),
            (DesktopPlatform::Windows, "windows"),
        ] {
            let target = ReleaseTarget::DesktopApp { platform };
            let json = serde_json::to_string(&target).unwrap();
            assert_eq!(json, format!(r#"{{"kind":"desktop_app","platform":"{name}"}}"#));
            assert_eq!(serde_json::from_str::<ReleaseTarget>(&json).unwrap(), target);
        }
    }
}
