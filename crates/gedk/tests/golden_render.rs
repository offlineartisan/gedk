//! Golden-image regression suite for the scene renderer.
//!
//! Every case builds a fixed [`Scene`] in logical pixels, renders it headlessly through
//! [`OffscreenGlRenderer`] (the same shaders and batch encoder as live windows) at scale factors
//! 1.0, 1.5 and 2.0, and compares the result against `tests/goldens/<case>@<scale>x.png`.
//!
//! - A pixel differs when any channel is off by more than [`CHANNEL_TOLERANCE`]. A case fails when
//!   more than [`MAX_DIFF_FRACTION`] of its pixels differ.
//! - Failures write `actual`, `expected` and `diff` PNGs to `target/golden-failures/`.
//! - `GEDK_UPDATE_GOLDENS=1 cargo test -p gedk --test golden_render` rewrites the
//!   references. Review the PNG diffs before committing them.
//! - Text cases need a headless `PlatformApp` for shaping and rasterization and skip any script
//!   whose font is missing. Point `GEDK_{LATIN,ARABIC}_FONT`, `GEDK_CJK_FONT` and
//!   `GEDK_EMOJI_FONT` at font files to override discovery.
#![cfg(target_os = "linux")]

use std::path::{Path, PathBuf};

use gedk::elements::svg::paint_svg_xml;
use gedk::geometry::{Bounds, point, px, size};
use gedk::platform::testing::{NotoFont, find_noto_font};
use gedk::platform::{
    AccessibilityMode, AtlasTile, Backend, BorderStyle, Corners, Edges, FontId, GradientColorSpace,
    GradientStop, KeyLocation, Modifiers, MonochromeSource, PlatformApp,
    PlatformConfig, PlatformEvent, PolychromeSource, QuadBackground, Rect, Scene, TextDirection,
    TextEngine, WindowId, key_name_to_keycode,
};
use gedk::renderer::OffscreenGlRenderer;
use gedk::{
    App, Context, Entity, IntoElement, PathBuilder, Render, Rgba, Styled, TextElement,
    TextInputState, TextStyle, TransformationMatrix, Window, div, rgb, text_input,
};

const SCALES: [f32; 3] = [1.0, 1.5, 2.0];
/// Per-channel difference (0-255) above which a pixel counts as differing.
const CHANNEL_TOLERANCE: u8 = 6;
/// Fraction of pixels allowed to differ before a case fails.
const MAX_DIFF_FRACTION: f64 = 0.002;

const WHITE: [f32; 4] = [1.0, 1.0, 1.0, 1.0];
const INK: [f32; 4] = [0.08, 0.09, 0.12, 1.0];
const BLUE: [f32; 4] = [0.20, 0.45, 0.95, 1.0];
const RED: [f32; 4] = [0.90, 0.20, 0.25, 1.0];
const GREEN: [f32; 4] = [0.15, 0.65, 0.35, 1.0];
const AMBER: [f32; 4] = [0.98, 0.70, 0.10, 1.0];

// ---------------------------------------------------------------------------------------------
// PNG I/O and comparison
// ---------------------------------------------------------------------------------------------

fn crate_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
}

fn goldens_dir() -> PathBuf {
    crate_dir().join("tests").join("goldens")
}

fn failures_dir() -> PathBuf {
    let target = std::env::var_os("CARGO_TARGET_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| crate_dir().join("..").join("..").join("target"));
    target.join("golden-failures")
}

fn update_requested() -> bool {
    std::env::var("GEDK_UPDATE_GOLDENS").is_ok_and(|v| v == "1")
}

fn write_png(path: &Path, w: u32, h: u32, rgba: &[u8]) {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).expect("create PNG directory");
    }
    let encoded = gedk::platform::encode_rgba_png(w, h, rgba).expect("encode PNG");
    std::fs::write(path, encoded).expect("write PNG");
}

fn read_png(path: &Path) -> Option<(u32, u32, Vec<u8>)> {
    let bytes = std::fs::read(path).ok()?;
    gedk::platform::decode_png_rgba(&bytes).ok()
}

/// Pixel comparison statistics between two equally sized RGBA8 buffers.
#[derive(Debug, Default, Clone, Copy)]
struct DiffStats {
    differing: usize,
    total: usize,
    max_delta: u8,
    mean_abs: f64,
}

impl DiffStats {
    fn fraction(&self) -> f64 {
        self.differing as f64 / self.total.max(1) as f64
    }
}

fn diff_stats(a: &[u8], b: &[u8], tolerance: u8) -> DiffStats {
    let mut stats = DiffStats {
        total: a.len() / 4,
        ..Default::default()
    };
    let mut sum = 0u64;
    for (pa, pb) in a.as_chunks::<4>().0.iter().zip(b.as_chunks::<4>().0.iter()) {
        let mut px_max = 0u8;
        for c in 0..4 {
            let d = pa[c].abs_diff(pb[c]);
            sum += u64::from(d);
            px_max = px_max.max(d);
        }
        stats.max_delta = stats.max_delta.max(px_max);
        if px_max > tolerance {
            stats.differing += 1;
        }
    }
    stats.mean_abs = sum as f64 / (a.len().max(1) as f64);
    stats
}

/// Diff visualization: differing pixels in red (brightness = delta), matches as faded grey.
fn diff_image(a: &[u8], b: &[u8], tolerance: u8) -> Vec<u8> {
    let mut out = Vec::with_capacity(a.len());
    for (pa, pb) in a.as_chunks::<4>().0.iter().zip(b.as_chunks::<4>().0.iter()) {
        let d = (0..4).map(|c| pa[c].abs_diff(pb[c])).max().unwrap_or(0);
        if d > tolerance {
            out.extend_from_slice(&[255, 255 - d.saturating_mul(4), 0, 255]);
        } else {
            let g = 200 + (u16::from(pb[0]) + u16::from(pb[1]) + u16::from(pb[2])) as u32 / 3 / 5;
            out.extend_from_slice(&[g as u8, g as u8, g as u8, 255]);
        }
    }
    out
}

/// Collects golden mismatches across a test so one run reports (or regenerates) every case.
#[derive(Default)]
struct GoldenSuite {
    failures: Vec<String>,
    checked: usize,
}

impl GoldenSuite {
    fn check(&mut self, name: &str, w: u32, h: u32, rgba: &[u8]) {
        assert!(
            w <= 256 && h <= 256,
            "golden {name} is {w}x{h}; keep references at or under 256x256"
        );
        self.checked += 1;
        let path = goldens_dir().join(format!("{name}.png"));
        if update_requested() {
            write_png(&path, w, h, rgba);
            return;
        }
        let Some((ew, eh, expected)) = read_png(&path) else {
            self.fail(name, w, h, rgba, None, "missing or unreadable reference");
            return;
        };
        if (ew, eh) != (w, h) {
            let msg = format!("size {w}x{h} != reference {ew}x{eh}");
            self.fail(name, w, h, rgba, None, &msg);
            return;
        }
        let stats = diff_stats(rgba, &expected, CHANNEL_TOLERANCE);
        if stats.fraction() > MAX_DIFF_FRACTION {
            let msg = format!(
                "{} of {} pixels differ ({:.3}%), max channel delta {}",
                stats.differing,
                stats.total,
                stats.fraction() * 100.0,
                stats.max_delta
            );
            self.fail(name, w, h, rgba, Some(&expected), &msg);
        }
    }

    fn fail(
        &mut self,
        name: &str,
        w: u32,
        h: u32,
        actual: &[u8],
        expected: Option<&[u8]>,
        msg: &str,
    ) {
        let dir = failures_dir();
        write_png(&dir.join(format!("{name}.actual.png")), w, h, actual);
        if let Some(expected) = expected {
            write_png(&dir.join(format!("{name}.expected.png")), w, h, expected);
            write_png(
                &dir.join(format!("{name}.diff.png")),
                w,
                h,
                &diff_image(actual, expected, CHANNEL_TOLERANCE),
            );
        }
        self.failures.push(format!("{name}: {msg}"));
    }

    fn finish(self) {
        if update_requested() {
            eprintln!(
                "updated {} golden(s) in {}",
                self.checked,
                goldens_dir().display()
            );
            return;
        }
        assert!(
            self.failures.is_empty(),
            "{} golden mismatch(es); actual/expected/diff PNGs in {}\n  {}\n\
             Re-run with GEDK_UPDATE_GOLDENS=1 after reviewing an intended change.",
            self.failures.len(),
            failures_dir().display(),
            self.failures.join("\n  ")
        );
    }
}

fn scale_tag(scale: f32) -> String {
    format!("{scale:.1}").replace(".0", "").replace('.', "_")
}

fn physical(logical: (f32, f32), scale: f32) -> (u32, u32) {
    (
        (logical.0 * scale).round() as u32,
        (logical.1 * scale).round() as u32,
    )
}

fn renderer() -> Option<OffscreenGlRenderer> {
    match OffscreenGlRenderer::new() {
        Ok(r) => Some(r),
        Err(err) => {
            eprintln!("skipping golden renders: no headless EGL context ({err})");
            None
        }
    }
}

/// Renders `build` at every scale in [`SCALES`] and checks each result against its golden.
fn check_case(
    suite: &mut GoldenSuite,
    gl: &mut OffscreenGlRenderer,
    name: &str,
    logical: (f32, f32),
    build: impl Fn(&mut Scene, f32),
) {
    for scale in SCALES {
        let mut scene = Scene::new();
        build(&mut scene, scale);
        let (w, h) = physical(logical, scale);
        let rgba = gl
            .render_scene_to_rgba(&scene, w, h, scale, WHITE)
            .unwrap_or_else(|e| panic!("render {name}@{scale}: {e}"));
        suite.check(&format!("{name}@{}x", scale_tag(scale)), w, h, &rgba);
    }
}

// ---------------------------------------------------------------------------------------------
// Geometry goldens
// ---------------------------------------------------------------------------------------------

fn corners(tl: f32, tr: f32, br: f32, bl: f32) -> Corners {
    Corners {
        top_left: tl,
        top_right: tr,
        bottom_right: br,
        bottom_left: bl,
    }
}

fn edges(t: f32, r: f32, b: f32, l: f32) -> Edges {
    Edges {
        top: t,
        right: r,
        bottom: b,
        left: l,
    }
}

fn build_rounded_quads(scene: &mut Scene, _scale: f32) {
    // Per-corner radii at fractional positions.
    scene.insert_quad(
        Rect::new(6.3, 6.6, 40.0, 28.0),
        BLUE,
        [0.0; 4],
        corners(0.0, 6.0, 14.0, 3.5),
        Edges::ZERO,
    );
    // Radii larger than half the size clamp to a pill / circle.
    scene.insert_quad(
        Rect::new(52.5, 6.25, 38.0, 14.0),
        RED,
        [0.0; 4],
        Corners::all(40.0),
        Edges::ZERO,
    );
    scene.insert_quad(
        Rect::new(56.0, 24.0, 22.0, 22.0),
        GREEN,
        [0.0; 4],
        Corners::all(11.0),
        Edges::ZERO,
    );
    // Uneven radii exceeding half the height on one side only.
    scene.insert_quad(
        Rect::new(6.0, 40.0, 50.0, 20.0),
        AMBER,
        [0.0; 4],
        corners(18.0, 2.0, 0.0, 18.0),
        Edges::ZERO,
    );
    // Translucent overlap: alpha compositing order.
    scene.insert_quad(
        Rect::new(62.2, 50.4, 28.0, 20.0),
        [0.2, 0.45, 0.95, 0.5],
        [0.0; 4],
        Corners::all(5.0),
        Edges::ZERO,
    );
    scene.insert_quad(
        Rect::new(70.6, 58.8, 20.0, 16.0),
        [0.9, 0.2, 0.25, 0.5],
        [0.0; 4],
        Corners::all(4.0),
        Edges::ZERO,
    );
    // Hairline-thin quads at integer and half-pixel positions.
    scene.insert_quad(
        Rect::new(6.0, 66.0, 40.0, 1.0),
        INK,
        [0.0; 4],
        Corners::ZERO,
        Edges::ZERO,
    );
    scene.insert_quad(
        Rect::new(6.0, 69.5, 40.0, 1.0),
        INK,
        [0.0; 4],
        Corners::ZERO,
        Edges::ZERO,
    );
    scene.insert_quad(
        Rect::new(6.0, 72.0, 40.0, 0.5),
        INK,
        [0.0; 4],
        Corners::ZERO,
        Edges::ZERO,
    );
}

fn build_borders(scene: &mut Scene, _scale: f32) {
    // Uniform 1px border at integer coordinates must stay crisp.
    scene.insert_quad(
        Rect::new(6.0, 6.0, 30.0, 20.0),
        WHITE,
        INK,
        Corners::ZERO,
        Edges::all(1.0),
    );
    // Uneven widths with rounded corners at fractional coordinates.
    scene.insert_quad(
        Rect::new(42.4, 6.3, 44.0, 24.0),
        [0.93, 0.95, 1.0, 1.0],
        BLUE,
        corners(10.0, 4.0, 10.0, 0.0),
        edges(1.0, 3.0, 5.0, 0.5),
    );
    // Border thicker than the radius (square inner corner) and translucent border over fill.
    scene.insert_quad(
        Rect::new(6.0, 34.0, 30.0, 24.0),
        AMBER,
        [0.0, 0.0, 0.0, 0.45],
        Corners::all(4.0),
        Edges::all(6.0),
    );
    // Border-only (transparent fill) circle.
    scene.insert_quad(
        Rect::new(44.0, 36.0, 22.0, 22.0),
        [0.0; 4],
        RED,
        Corners::all(11.0),
        Edges::all(2.0),
    );
    // Dashed borders, rounded and square.
    scene.insert_quad_ex(
        Rect::new(70.0, 36.0, 20.0, 22.0),
        QuadBackground::Solid(WHITE),
        GREEN,
        Corners::ZERO,
        Edges::all(2.0),
        BorderStyle::Dashed,
    );
    scene.insert_quad_ex(
        Rect::new(6.5, 62.5, 84.0, 14.0),
        QuadBackground::Solid([0.97, 0.97, 0.97, 1.0]),
        INK,
        Corners::all(7.0),
        Edges::all(1.5),
        BorderStyle::Dashed,
    );
}

fn build_shadows(scene: &mut Scene, _scale: f32) {
    let cases = [
        (Rect::new(10.0, 10.0, 24.0, 18.0), 0.0, 0.0),
        (Rect::new(48.0, 10.0, 24.0, 18.0), 2.0, 4.0),
        (Rect::new(10.0, 46.0, 24.0, 18.0), 6.0, 2.0),
        (Rect::new(52.0, 48.0, 20.0, 14.0), 14.0, 7.0),
    ];
    for (rect, blur, radius) in cases {
        scene.insert_shadow(rect, Corners::all(radius), [0.0, 0.0, 0.0, 0.55], blur);
        scene.insert_quad(rect, WHITE, [0.0; 4], Corners::all(radius), Edges::ZERO);
    }
    // Coloured inset shadow inside a rounded card.
    let card = Rect::new(80.0, 10.0, 14.0, 30.0);
    scene.insert_quad(
        card,
        [0.95, 0.96, 1.0, 1.0],
        [0.0; 4],
        Corners::all(5.0),
        Edges::ZERO,
    );
    scene.insert_shadow_ex(
        card,
        Corners::all(5.0),
        Rect::new(
            card.x + 3.0,
            card.y + 3.0,
            card.width - 6.0,
            card.height - 6.0,
        ),
        Corners::all(3.0),
        [0.2, 0.3, 0.9, 0.6],
        3.0,
        true,
    );
}

fn gradient(
    angle_deg: f32,
    space: GradientColorSpace,
    c0: [f32; 4],
    p0: f32,
    c1: [f32; 4],
    p1: f32,
) -> QuadBackground {
    QuadBackground::LinearGradient {
        angle_deg,
        color_space: space,
        stops: [
            GradientStop {
                color: c0,
                percentage: p0,
            },
            GradientStop {
                color: c1,
                percentage: p1,
            },
        ],
    }
}

fn build_gradients(scene: &mut Scene, _scale: f32) {
    let srgb = GradientColorSpace::Srgb;
    let oklab = GradientColorSpace::Oklab;
    let rows: [(QuadBackground, Rect); 8] = [
        (
            gradient(90.0, srgb, BLUE, 0.0, RED, 1.0),
            Rect::new(4.0, 4.0, 44.0, 16.0),
        ),
        (
            gradient(90.0, oklab, BLUE, 0.0, RED, 1.0),
            Rect::new(52.0, 4.0, 44.0, 16.0),
        ),
        (
            gradient(180.0, srgb, AMBER, 0.25, GREEN, 0.75),
            Rect::new(4.0, 24.0, 20.0, 28.0),
        ),
        (
            gradient(180.0, oklab, AMBER, 0.25, GREEN, 0.75),
            Rect::new(28.0, 24.0, 20.0, 28.0),
        ),
        (
            gradient(45.0, srgb, [1.0, 1.0, 1.0, 1.0], 0.0, INK, 1.0),
            Rect::new(52.0, 24.0, 44.0, 28.0),
        ),
        // Fades to fully transparent black: must not darken mid-way (CSS premultiplied rule).
        (
            gradient(90.0, srgb, RED, 0.0, [0.0; 4], 1.0),
            Rect::new(4.0, 56.0, 44.0, 14.0),
        ),
        (
            gradient(90.0, oklab, BLUE, 0.0, [0.0; 4], 1.0),
            Rect::new(52.0, 56.0, 44.0, 14.0),
        ),
        // Hard stop (both stops at the same position).
        (
            gradient(0.0, srgb, GREEN, 0.5, BLUE, 0.5),
            Rect::new(4.0, 74.0, 92.0, 8.0),
        ),
    ];
    for (bg, rect) in rows {
        scene.insert_quad_ex(
            rect,
            bg,
            [0.0; 4],
            Corners::all(3.0),
            Edges::ZERO,
            BorderStyle::Solid,
        );
    }
}

fn build_clipping(scene: &mut Scene, _scale: f32) {
    // A rounded, bordered quad clipped by a fractional rectangular content mask.
    scene.with_content_mask(Rect::new(8.4, 8.6, 30.3, 26.2), |scene| {
        scene.insert_quad(
            Rect::new(4.0, 4.0, 40.0, 36.0),
            BLUE,
            INK,
            Corners::all(12.0),
            Edges::all(2.0),
        );
    });
    // Nested masks intersect.
    scene.with_content_mask(Rect::new(50.0, 6.0, 40.0, 40.0), |scene| {
        scene.with_content_mask(Rect::new(60.0, 0.0, 60.0, 30.0), |scene| {
            scene.insert_quad(
                Rect::new(44.0, 10.0, 50.0, 30.0),
                RED,
                [0.0; 4],
                Corners::all(15.0),
                Edges::ZERO,
            );
            scene.insert_underline(Rect::new(44.0, 24.0, 60.0, 4.0), INK, 2.0, false);
        });
    });
    // Shadow and gradient clipped together.
    scene.with_content_mask(Rect::new(6.0, 46.0, 44.0, 30.0), |scene| {
        let r = Rect::new(14.0, 54.0, 50.0, 30.0);
        scene.insert_shadow(r, Corners::all(8.0), [0.0, 0.0, 0.0, 0.5], 4.0);
        scene.insert_quad_ex(
            r,
            gradient(135.0, GradientColorSpace::Oklab, AMBER, 0.0, GREEN, 1.0),
            [0.0; 4],
            Corners::all(8.0),
            Edges::ZERO,
            BorderStyle::Solid,
        );
    });
}

fn build_underlines(scene: &mut Scene, _scale: f32) {
    scene.insert_underline(Rect::new(6.0, 6.0, 80.0, 2.0), INK, 1.0, false);
    scene.insert_underline(Rect::new(6.0, 12.5, 80.0, 2.0), BLUE, 2.0, false);
    scene.insert_underline(Rect::new(6.3, 20.25, 80.0, 3.0), RED, 1.5, false);
    scene.insert_underline(Rect::new(6.0, 28.0, 80.0, 6.0), RED, 1.0, true);
    scene.insert_underline(Rect::new(6.0, 38.0, 80.0, 8.0), GREEN, 2.0, true);
}

fn build_paths(scene: &mut Scene, _scale: f32) {
    // Filled five-pointed star with sharp concave corners.
    let mut star = PathBuilder::fill();
    let (cx, cy) = (22.0f32, 22.0f32);
    for i in 0..10 {
        let r = if i % 2 == 0 { 17.0 } else { 7.0 };
        let a = std::f32::consts::PI * (i as f32) / 5.0 - std::f32::consts::FRAC_PI_2;
        let p = point(px(cx + r * a.cos()), px(cy + r * a.sin()));
        if i == 0 {
            star.move_to(p);
        } else {
            star.line_to(p);
        }
    }
    star.close();
    scene.insert_path_triangles(star.build().expect("star").vertices(), BLUE);

    // Filled circle and curved blob.
    let mut circle = PathBuilder::fill();
    circle.circle(point(px(62.3), px(20.6)), px(13.0));
    scene.insert_path_triangles(circle.build().expect("circle").vertices(), RED);

    // Translucent even-odd ring: the hole edge anti-aliases into the hole.
    let mut ring =
        PathBuilder::fill().with_style(gedk::PathStyle::Fill(gedk::FillOptions {
            fill_rule: gedk::FillRule::EvenOdd,
        }));
    ring.circle(point(px(86.0), px(12.0)), px(7.0));
    ring.circle(point(px(86.0), px(12.0)), px(3.5));
    scene.insert_path_triangles(
        ring.build().expect("ring").vertices(),
        [0.15, 0.65, 0.35, 0.6],
    );

    // Strokes: 1px horizontal at integer y, 2.5px diagonal, 0.5px hairline curve.
    let mut h = PathBuilder::stroke(px(1.0));
    h.move_to(point(px(6.0), px(46.5)));
    h.line_to(point(px(90.0), px(46.5)));
    scene.insert_path_triangles(h.build().expect("h").vertices(), INK);

    let mut d = PathBuilder::stroke(px(2.5));
    d.move_to(point(px(6.0), px(76.0)));
    d.line_to(point(px(40.0), px(52.0)));
    d.line_to(point(px(52.0), px(74.0)));
    scene.insert_path_triangles(d.build().expect("d").vertices(), GREEN);

    let mut c = PathBuilder::stroke(px(0.5));
    c.move_to(point(px(56.0), px(76.0)));
    c.cubic_bezier_to(
        point(px(92.0), px(56.0)),
        point(px(64.0), px(40.0)),
        point(px(82.0), px(84.0)),
    );
    scene.insert_path_triangles(c.build().expect("c").vertices(), INK);
}

fn build_svg(scene: &mut Scene, scale: f32) {
    const ICON: &str = r#"<svg viewBox="0 0 24 24"><path d="M12 2L15 9H22L16.5 13.5L18.5 21L12 16.5L5.5 21L7.5 13.5L2 9H9Z"/><circle cx="12" cy="12" r="2.5"/></svg>"#;
    let mut window = Window::new(WindowId::PRIMARY, size(px(96.0), px(48.0)), scale);
    for (i, (x, sz)) in [(4.0f32, 16.0f32), (24.3, 24.0), (52.0, 40.0)]
        .into_iter()
        .enumerate()
    {
        let tint = [BLUE, RED, INK][i];
        paint_svg_xml(
            ICON,
            Bounds::new(point(px(x), px(4.0)), size(px(sz), px(sz))),
            gedk::Rgba {
                r: tint[0],
                g: tint[1],
                b: tint[2],
                a: tint[3],
            },
            TransformationMatrix::IDENTITY,
            &mut window,
        );
    }
    window.scene_mut().finish();
    *scene = window.scene().clone();
}

// ---------------------------------------------------------------------------------------------
// Sprites and images
// ---------------------------------------------------------------------------------------------

/// 16x16 checkerboard with a transparent-black border (exposes filtering fringes).
fn sample_image() -> (u32, u32, Vec<u8>) {
    let (w, h) = (16u32, 16u32);
    let mut px = vec![0u8; (w * h * 4) as usize];
    for y in 0..h {
        for x in 0..w {
            let i = ((y * w + x) * 4) as usize;
            if (2..14).contains(&x) && (2..14).contains(&y) {
                let c: [u8; 4] = if ((x / 3) + (y / 3)) % 2 == 0 {
                    [230, 40, 50, 255]
                } else {
                    [40, 110, 240, 255]
                };
                px[i..i + 4].copy_from_slice(&c);
            }
        }
    }
    (w, h, px)
}

/// 12x12 A8 ring icon, stored as `[255, 255, 255, alpha]`.
fn ring_mask() -> (u32, u32, Vec<u8>) {
    let (w, h) = (12u32, 12u32);
    let mut out = vec![0u8; (w * h * 4) as usize];
    for y in 0..h {
        for x in 0..w {
            let dx = x as f32 + 0.5 - 6.0;
            let dy = y as f32 + 0.5 - 6.0;
            let d = (dx * dx + dy * dy).sqrt();
            let cov = (1.0 - ((d - 4.0).abs() - 1.2)).clamp(0.0, 1.0);
            let i = ((y * w + x) * 4) as usize;
            out[i..i + 4].copy_from_slice(&[255, 255, 255, (cov * 255.0).round() as u8]);
        }
    }
    (w, h, out)
}

fn build_sprites(
    scene: &mut Scene,
    _scale: f32,
    image: gedk::platform::ImageId,
    mask: gedk::platform::ImageId,
) {
    let full = AtlasTile {
        u0: 0.0,
        v0: 0.0,
        u1: 1.0,
        v1: 1.0,
    };
    // Monochrome mask tinted at native size, upscaled and at a fractional position.
    for (i, (rect, color)) in [
        (Rect::new(4.0, 4.0, 12.0, 12.0), INK),
        (Rect::new(20.0, 4.0, 24.0, 24.0), BLUE),
        (Rect::new(48.5, 4.25, 9.0, 9.0), RED),
    ]
    .into_iter()
    .enumerate()
    {
        let _ = i;
        scene.insert_monochrome_sprite_ex(
            rect,
            MonochromeSource::Atlas(full),
            color,
            1.0,
            TransformationMatrix::IDENTITY,
            false,
            false,
            Some(mask),
        );
    }
    // Rotated monochrome sprite.
    scene.insert_monochrome_sprite_ex(
        Rect::new(64.0, 6.0, 20.0, 20.0),
        MonochromeSource::Atlas(full),
        GREEN,
        1.0,
        TransformationMatrix::rotate_around(74.0, 16.0, 0.6),
        false,
        false,
        Some(mask),
    );
    // Polychrome image: upscaled 3x, downscaled, rounded, translucent, grayscale, cropped.
    scene.insert_polychrome_sprite(
        Rect::new(4.0, 32.0, 48.0, 48.0),
        PolychromeSource::Image(image),
        Corners::ZERO,
        1.0,
        false,
    );
    scene.insert_polychrome_sprite(
        Rect::new(56.3, 32.6, 10.0, 10.0),
        PolychromeSource::Image(image),
        Corners::ZERO,
        1.0,
        false,
    );
    scene.insert_polychrome_sprite(
        Rect::new(70.0, 32.0, 24.0, 24.0),
        PolychromeSource::Image(image),
        Corners::all(8.0),
        1.0,
        false,
    );
    scene.insert_polychrome_sprite(
        Rect::new(56.0, 58.0, 18.0, 18.0),
        PolychromeSource::Image(image),
        Corners::ZERO,
        0.5,
        false,
    );
    scene.insert_polychrome_sprite_ex(
        Rect::new(76.0, 58.0, 18.0, 18.0),
        PolychromeSource::Image(image),
        Corners::all(3.0),
        1.0,
        true,
        Some(AtlasTile {
            u0: 0.125,
            v0: 0.125,
            u1: 0.625,
            v1: 0.625,
        }),
    );
}

#[test]
fn golden_geometry() {
    let Some(mut gl) = renderer() else { return };
    let mut suite = GoldenSuite::default();
    check_case(
        &mut suite,
        &mut gl,
        "quads_rounded",
        (96.0, 80.0),
        build_rounded_quads,
    );
    check_case(
        &mut suite,
        &mut gl,
        "quads_borders",
        (96.0, 80.0),
        build_borders,
    );
    check_case(&mut suite, &mut gl, "shadows", (100.0, 80.0), build_shadows);
    check_case(
        &mut suite,
        &mut gl,
        "gradients",
        (100.0, 86.0),
        build_gradients,
    );
    check_case(
        &mut suite,
        &mut gl,
        "clipping",
        (96.0, 80.0),
        build_clipping,
    );
    check_case(
        &mut suite,
        &mut gl,
        "underlines",
        (92.0, 50.0),
        build_underlines,
    );
    check_case(&mut suite, &mut gl, "paths", (96.0, 86.0), build_paths);
    check_case(&mut suite, &mut gl, "svg", (96.0, 48.0), build_svg);
    suite.finish();
}

#[test]
fn golden_sprites_and_images() {
    let Some(mut gl) = renderer() else { return };
    let (iw, ih, img) = sample_image();
    let image = gl
        .register_rgba_image(iw, ih, &img)
        .expect("register image");
    let (mw, mh, m) = ring_mask();
    let mask = gl.register_rgba_image(mw, mh, &m).expect("register mask");
    let mut suite = GoldenSuite::default();
    check_case(
        &mut suite,
        &mut gl,
        "sprites",
        (98.0, 82.0),
        |scene, scale| build_sprites(scene, scale, image, mask),
    );
    suite.finish();
}

// ---------------------------------------------------------------------------------------------
// Text goldens
// ---------------------------------------------------------------------------------------------

fn font_override_or(var: &str, candidates: &[&str]) -> Option<PathBuf> {
    if let Some(path) = std::env::var_os(var).filter(|v| !v.is_empty()) {
        let path = PathBuf::from(path);
        return path.is_file().then_some(path);
    }
    candidates.iter().map(PathBuf::from).find(|p| p.is_file())
}

fn cjk_font() -> Option<PathBuf> {
    font_override_or(
        "GEDK_CJK_FONT",
        &[
            "/usr/share/fonts/noto-cjk/NotoSansCJK-Regular.ttc",
            "/usr/share/fonts/opentype/noto/NotoSansCJK-Regular.ttc",
            "/usr/share/fonts/google-noto-cjk/NotoSansCJK-Regular.ttc",
        ],
    )
}

fn emoji_font() -> Option<PathBuf> {
    font_override_or(
        "GEDK_EMOJI_FONT",
        &[
            "/usr/share/fonts/noto/NotoColorEmoji.ttf",
            "/usr/share/fonts/truetype/noto/NotoColorEmoji.ttf",
            "/usr/share/fonts/google-noto-emoji/NotoColorEmoji.ttf",
        ],
    )
}

struct TextLine {
    name: &'static str,
    /// `(text, font)` spans shaped into one line.
    spans: Vec<(&'static str, gedk::platform::FontId)>,
    direction: TextDirection,
    color: [f32; 4],
}

fn insert_text_line(
    engine: &TextEngine,
    scene: &mut Scene,
    line: &TextLine,
    logical_size: f32,
    scale: f32,
    origin: (f32, f32),
) {
    let phys_size = (logical_size * scale).round().max(1.0) as u32;
    let mut shaped = engine
        .create_shaped_text(line.direction)
        .expect("shaped text");
    for (text, font) in &line.spans {
        shaped
            .add_string(text, *font, phys_size, None, None)
            .expect("add span");
    }
    shaped.shape().expect("shape");
    let glyphs = shaped.glyphs().expect("glyphs");
    scene.insert_shaped_glyphs_scaled(&glyphs, origin.0, origin.1, line.color, scale);
}

/// Bitmap-strike colour fonts (NotoColorEmoji is a 109 ppem CBDT strike) must be scaled to the
/// requested size. The ink of each emoji should be about one em, not the native strike size.
fn assert_emoji_ink_fits_font_size(rgba: &[u8], w: u32, h: u32, em_px: f32, text: &str) {
    let (mut x0, mut y0, mut x1, mut y1) = (u32::MAX, u32::MAX, 0, 0);
    for y in 0..h {
        for x in 0..w {
            let i = ((y * w + x) * 4) as usize;
            if rgba[i..i + 3].iter().any(|&c| c < 247) {
                x0 = x0.min(x);
                y0 = y0.min(y);
                x1 = x1.max(x + 1);
                y1 = y1.max(y + 1);
            }
        }
    }
    assert!(x1 > x0, "emoji line rendered no ink");
    let count = text.chars().count() as f32;
    let (ink_w, ink_h) = ((x1 - x0) as f32, (y1 - y0) as f32);
    assert!(
        ink_h <= em_px * 1.25 && ink_w <= em_px * 1.25 * count,
        "emoji ink {ink_w}x{ink_h} px exceeds {count} em boxes of {em_px} px; \
         colour bitmap strike was not scaled to the font size"
    );
    assert!(
        ink_h >= em_px * 0.6,
        "emoji ink height {ink_h} px is far below the {em_px} px em"
    );
}

/// Glyph bitmaps are rasterized at whole-pixel offsets, so a glyph whose pen position falls
/// between device pixels must snap to the grid rather than be smeared by bilinear filtering. The
/// glyph drawn 0.4 device px off the grid must match the grid-aligned one.
fn fidelity_glyphs_snap_to_pixel_grid(
    gl: &mut OffscreenGlRenderer,
    engine: &TextEngine,
    latin: gedk::platform::FontId,
) {
    let line = TextLine {
        name: "glyph_snap",
        spans: vec![("H", latin)],
        direction: TextDirection::Ltr,
        color: INK,
    };
    let logical = (24.0, 24.0);
    for scale in SCALES {
        let (w, h) = physical(logical, scale);
        let render = |gl: &mut OffscreenGlRenderer, origin: (f32, f32)| {
            let mut scene = Scene::new();
            insert_text_line(engine, &mut scene, &line, 13.0, scale, origin);
            gl.render_scene_with_text_to_rgba(&scene, engine, w, h, scale, WHITE)
                .expect("render glyph_snap")
        };
        // Whole device pixels at every scale in SCALES.
        let aligned = render(gl, (4.0, 18.0));
        let off_grid = render(gl, (4.0 + 0.4 / scale, 18.0 + 0.4 / scale));
        assert_close_to_reference(
            &format!("glyph_snap@{}x", scale_tag(scale)),
            w,
            h,
            &off_grid,
            &aligned,
            1,
            0.0,
            0.05,
        );
    }
}

/// Measures text crispness on a white background: returns `(opaque_ink_px, soft_fringe_px)`
/// where `opaque_ink_px` are pixels close to the dark ink color (luma <= 64) and `soft_fringe_px`
/// are intermediate anti-aliased pixels (64 < luma < 240).
fn text_sharpness_counts(rgba: &[u8]) -> (usize, usize) {
    let mut opaque_ink = 0usize;
    let mut soft_fringe = 0usize;
    for px in rgba.as_chunks::<4>().0.iter() {
        let luma = (u16::from(px[0]) * 77 + u16::from(px[1]) * 150 + u16::from(px[2]) * 29) >> 8;
        if luma <= 64 {
            opaque_ink += 1;
        } else if luma < 240 {
            soft_fringe += 1;
        }
    }
    (opaque_ink, soft_fringe)
}

/// UI text painted through `Window::paint_text`, `TextElement`, and `TextInput` must
/// rasterize at the window's device scale (crisp 1:1 device pixels matching the harness path),
/// keep layout/advance metrics in logical pixels, preserve 1x vs 2x isolation on a shared
/// renderer, keep color emoji sizing accurate, and keep `TextInput` selection/caret aligned.
fn fidelity_window_ui_text_hidpi(
    gl: &mut OffscreenGlRenderer,
    platform: &PlatformApp,
    engine: &TextEngine,
    latin: FontId,
    emoji: Option<FontId>,
) {
    let mut ui_app = App::new();
    ui_app.attach_text_engine(platform.text_engine(), Some(latin));
    if let Some(emoji_font) = emoji {
        ui_app.register_font_family("emoji", emoji_font);
    }

    let sample = "Hamburgefonstiv 0123 AV.";
    let logical = (120.0, 24.0);
    let font_size = 13.0f32;
    let origin = (4.3f32, 4.0f32);
    let ink_rgba = Rgba {
        r: INK[0],
        g: INK[1],
        b: INK[2],
        a: INK[3],
    };
    let style = TextStyle {
        color: ink_rgba,
        font_size: px(font_size),
        font_family: None,
        underline: None,
        ..Default::default()
    };
    let line = TextLine {
        name: "window_paint_text",
        spans: vec![(sample, latin)],
        direction: TextDirection::Ltr,
        color: INK,
    };

    // Helper: render crisp reference via the harness path at the exact same baseline as paint_text.
    let render_reference =
        |gl: &mut OffscreenGlRenderer, scale: f32, pos: (f32, f32)| -> (Vec<u8>, f32) {
            let phys_size = (font_size * scale).round().max(1.0) as u32;
            let mut shaped = engine
                .create_shaped_text(TextDirection::Ltr)
                .expect("shaped text");
            shaped
                .add_string(sample, latin, phys_size, None, None)
                .expect("add span");
            shaped.shape().expect("shape");
            let (phys_w, _, phys_ascent, _) = shaped.metrics().expect("metrics");
            let logical_ascent = (phys_ascent / scale).max(font_size * 0.75);
            let mut ref_scene = Scene::new();
            insert_text_line(
                engine,
                &mut ref_scene,
                &line,
                font_size,
                scale,
                (pos.0, pos.1 + logical_ascent),
            );
            let (w, h) = physical(logical, scale);
            let rgba = gl
                .render_scene_with_text_to_rgba(&ref_scene, engine, w, h, scale, WHITE)
                .expect("render reference");
            (rgba, phys_w / scale)
        };

    // 1. Window::paint_text at 1.0x, 1.5x, 2.0x must match the crisp harness path and return
    //    logical advance widths (not scaled up by device scale).
    let mut ref_renders = Vec::new();
    let mut paint_widths = Vec::new();
    for scale in SCALES {
        let (reference, ref_logical_w) = render_reference(gl, scale, origin);
        let (ref_opaque, ref_fringe) = text_sharpness_counts(&reference);

        let mut win = Window::new(WindowId::PRIMARY, size(px(logical.0), px(logical.1)), scale);
        let paint_w = win.paint_text(
            point(px(origin.0), px(origin.1)),
            sample,
            &style,
            &mut ui_app,
        );
        win.scene_mut().finish();

        let (w, h) = physical(logical, scale);
        let actual = gl
            .render_scene_with_text_to_rgba(win.scene(), engine, w, h, scale, WHITE)
            .expect("render paint_text");
        let (act_opaque, act_fringe) = text_sharpness_counts(&actual);
        eprintln!(
            "hidpi paint_text@{}x: actual(opaque={act_opaque}, fringe={act_fringe}) \
             vs ref(opaque={ref_opaque}, fringe={ref_fringe}), width={paint_w:.2} (ref {ref_logical_w:.2})",
            scale_tag(scale),
        );

        assert_close_to_reference(
            &format!("window_paint_text@{}x", scale_tag(scale)),
            w,
            h,
            &actual,
            &reference,
            1,
            0.0,
            0.05,
        );
        if scale >= 2.0 {
            assert!(
                act_opaque > act_fringe,
                "paint_text@{scale}x should have crisp stems (opaque={act_opaque} > fringe={act_fringe})"
            );
        }
        paint_widths.push((scale, paint_w, ref_logical_w));
        ref_renders.push((scale, w, h, reference, win.scene().clone()));
    }
    for &(scale, paint_w, ref_logical_w) in &paint_widths {
        assert!(
            (paint_w - ref_logical_w).abs() < 0.5,
            "paint_text@{scale}x logical advance {paint_w} != expected {ref_logical_w}"
        );
    }
    // Logical advance at 2.0x must stay in logical pixels (close to 1.0x, never doubled).
    let w_1x = paint_widths[0].1;
    let w_2x = paint_widths[2].1;
    assert!(
        (w_2x - w_1x).abs() / w_1x.max(1.0) < 0.15,
        "2x logical width {w_2x} diverged from 1x width {w_1x}"
    );

    // 2. Shared renderer interleaving: 1x and 2x windows sharing one OffscreenGlRenderer must not
    //    collide in the glyph atlas or retained scene cache, including 1x@26px vs 2x@13px.
    let (_, w1, h1, ref_1x, scene_1x) = &ref_renders[0];
    let (_, w2, h2, ref_2x, scene_2x) = &ref_renders[2];
    let interleaved_1x = gl
        .render_scene_with_text_to_rgba(scene_1x, engine, *w1, *h1, 1.0, WHITE)
        .expect("interleaved 1x");
    assert_close_to_reference(
        "window_paint_text_shared_1x",
        *w1,
        *h1,
        &interleaved_1x,
        ref_1x,
        1,
        0.0,
        0.05,
    );
    let interleaved_2x = gl
        .render_scene_with_text_to_rgba(scene_2x, engine, *w2, *h2, 2.0, WHITE)
        .expect("interleaved 2x");
    assert_close_to_reference(
        "window_paint_text_shared_2x",
        *w2,
        *h2,
        &interleaved_2x,
        ref_2x,
        1,
        0.0,
        0.05,
    );

    // Same physical raster size (26px): 1x window at 26px logical vs 2x window at 13px logical.
    let mut win_1x_big = Window::new(WindowId::PRIMARY, size(px(240.0), px(48.0)), 1.0);
    let big_style = TextStyle {
        font_size: px(26.0),
        ..style.clone()
    };
    let big_w = win_1x_big.paint_text(point(px(4.0), px(4.0)), sample, &big_style, &mut ui_app);
    win_1x_big.scene_mut().finish();
    assert!(
        big_w > w_2x * 1.6,
        "1x@26px logical width ({big_w}) should be ~2x 2x@13px logical width ({w_2x})"
    );
    let _ = gl
        .render_scene_with_text_to_rgba(win_1x_big.scene(), engine, 240, 48, 1.0, WHITE)
        .expect("render 1x@26px");
    let after_big_2x = gl
        .render_scene_with_text_to_rgba(scene_2x, engine, *w2, *h2, 2.0, WHITE)
        .expect("render 2x@13px after 1x@26px");
    assert_close_to_reference(
        "window_paint_text_after_1x_26px",
        *w2,
        *h2,
        &after_big_2x,
        ref_2x,
        1,
        0.0,
        0.05,
    );

    // 3. TextElement through Window::draw at scale 2.0 renders crisp 2x glyphs and keeps
    //    layout in logical pixels (Taffy rounds padding to integer logical pixels, so use 4.0).
    struct LabelView(&'static str);
    impl Render for LabelView {
        fn render(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
            div()
                .size_full()
                .pl(px(4.0))
                .pt(px(4.0))
                .text_size(px(13.0))
                .text_color(Rgba {
                    r: INK[0],
                    g: INK[1],
                    b: INK[2],
                    a: INK[3],
                })
                .child(TextElement::new(self.0).nowrap())
        }
    }
    let (ref_2x_int, _) = render_reference(gl, 2.0, (4.0, 4.0));
    let label_view = ui_app.new_entity(|_| LabelView(sample));
    let mut win_el = Window::new(WindowId::PRIMARY, size(px(logical.0), px(logical.1)), 2.0);
    win_el.draw(&label_view, &mut ui_app);
    let el_rgba = gl
        .render_scene_with_text_to_rgba(win_el.scene(), engine, *w2, *h2, 2.0, WHITE)
        .expect("render TextElement@2x");
    assert_close_to_reference(
        "window_text_element@2x",
        *w2,
        *h2,
        &el_rgba,
        &ref_2x_int,
        1,
        0.0,
        0.05,
    );

    // 3b. Wrapping TextElement cache isolation across a scale change where physical size matches
    //     (24px logical @ 1x vs 12px logical @ 2x both shape at 24 physical px).
    struct WrapScaleView {
        font_size: f32,
    }
    impl Render for WrapScaleView {
        fn render(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
            div()
                .w(px(140.0))
                .h(px(120.0))
                .text_size(px(self.font_size))
                .child(TextElement::new("Alpha Beta Gamma Delta"))
        }
    }
    let wrap_view = ui_app.new_entity(|_| WrapScaleView { font_size: 24.0 });
    let mut win_wrap = Window::new(WindowId::PRIMARY, size(px(140.0), px(120.0)), 1.0);
    win_wrap.draw(&wrap_view, &mut ui_app);
    let max_y_1x_24 = win_wrap
        .scene()
        .monochrome_sprites()
        .iter()
        .map(|s| s.bounds.y)
        .fold(0.0f32, f32::max);
    wrap_view.update(&mut ui_app, |v, cx| {
        v.font_size = 12.0;
        cx.notify();
    });
    win_wrap.set_viewport_size(size(px(140.0), px(120.0)), 2.0);
    win_wrap.draw(&wrap_view, &mut ui_app);
    let max_y_2x_12 = win_wrap
        .scene()
        .monochrome_sprites()
        .iter()
        .map(|s| s.bounds.y)
        .fold(0.0f32, f32::max);
    assert!(
        max_y_2x_12 < max_y_1x_24 * 0.7,
        "12px@2x wrapped text (max_y={max_y_2x_12}) should not inherit 24px@1x cached logical advances (max_y={max_y_1x_24})"
    );

    // 3c. Rendering the same unchanged Scene at two scales must re-snap glyph origins for the
    //     target scale instead of reusing the prior scale's retained VBO.
    let mut snap_scene = Scene::new();
    snap_scene.set_batch_coalescing(true);
    insert_text_line(engine, &mut snap_scene, &line, font_size, 2.0, (4.25, 17.5));
    snap_scene.finish();
    let _ = gl
        .render_scene_with_text_to_rgba(&snap_scene, engine, *w1, *h1, 1.0, WHITE)
        .expect("retained scene at 1x");
    let reused_at_2x = gl
        .render_scene_with_text_to_rgba(&snap_scene, engine, *w2, *h2, 2.0, WHITE)
        .expect("retained scene at 2x");
    let mut fresh_snap_scene = Scene::new();
    fresh_snap_scene.set_batch_coalescing(true);
    insert_text_line(
        engine,
        &mut fresh_snap_scene,
        &line,
        font_size,
        2.0,
        (4.25, 17.5),
    );
    fresh_snap_scene.finish();
    let fresh_at_2x = gl
        .render_scene_with_text_to_rgba(&fresh_snap_scene, engine, *w2, *h2, 2.0, WHITE)
        .expect("fresh scene at 2x");
    assert_close_to_reference(
        "retained_scene_resnap_1x_to_2x",
        *w2,
        *h2,
        &reused_at_2x,
        &fresh_at_2x,
        0,
        0.0,
        0.0,
    );

    // 4. Color emoji painted through Window::paint_text at 2.0x must stay 1em in logical
    //    pixels and match the crisp 2x harness render.
    if let Some(emoji_font) = emoji {
        let emoji_text = "🙂👍🎉";
        let emoji_style = TextStyle {
            color: ink_rgba,
            font_size: px(font_size),
            font_family: Some("emoji".into()),
            underline: None,
            ..Default::default()
        };
        let mut win_emoji = Window::new(WindowId::PRIMARY, size(px(logical.0), px(logical.1)), 2.0);
        let _ = win_emoji.paint_text(
            point(px(origin.0), px(origin.1)),
            emoji_text,
            &emoji_style,
            &mut ui_app,
        );
        win_emoji.scene_mut().finish();
        let actual_emoji = gl
            .render_scene_with_text_to_rgba(win_emoji.scene(), engine, *w2, *h2, 2.0, WHITE)
            .expect("render emoji paint_text@2x");
        assert_emoji_ink_fits_font_size(&actual_emoji, *w2, *h2, font_size * 2.0, emoji_text);

        let phys_size = (font_size * 2.0).round() as u32;
        let mut shaped = engine
            .create_shaped_text(TextDirection::Ltr)
            .expect("shaped emoji");
        shaped
            .add_string(emoji_text, emoji_font, phys_size, None, None)
            .expect("add emoji");
        shaped.shape().expect("shape emoji");
        let (_, _, phys_asc, _) = shaped.metrics().expect("emoji metrics");
        let emoji_line = TextLine {
            name: "window_emoji",
            spans: vec![(emoji_text, emoji_font)],
            direction: TextDirection::Ltr,
            color: INK,
        };
        let mut ref_emoji_scene = Scene::new();
        insert_text_line(
            engine,
            &mut ref_emoji_scene,
            &emoji_line,
            font_size,
            2.0,
            (origin.0, origin.1 + (phys_asc / 2.0).max(font_size * 0.75)),
        );
        let ref_emoji = gl
            .render_scene_with_text_to_rgba(&ref_emoji_scene, engine, *w2, *h2, 2.0, WHITE)
            .expect("render ref emoji@2x");
        assert_close_to_reference(
            "window_paint_text_emoji@2x",
            *w2,
            *h2,
            &actual_emoji,
            &ref_emoji,
            1,
            0.0,
            0.05,
        );
    }

    // 5. TextInput at scale 2.0: glyphs rasterize at 2x while selection and caret align with
    //    painted glyph positions in logical coordinates.
    struct InputView {
        state: Entity<TextInputState>,
    }
    impl Render for InputView {
        fn render(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
            div().size_full().child(
                text_input(&self.state)
                    .w(px(200.0))
                    .h(px(36.0))
                    .text_size(px(14.0))
                    .selection_color(rgb(0x3b82f6))
                    .caret_color(rgb(0xf8fafc)),
            )
        }
    }
    let input_state = ui_app.new_entity(|cx| {
        let mut st = TextInputState::new(cx);
        st.set_text("Hello HiDPI");
        st
    });
    let focus_handle = input_state.read(&ui_app).focus_handle().clone();
    let input_view = ui_app.new_entity(|_| InputView {
        state: input_state.clone(),
    });
    let mut win_in = Window::new(WindowId::PRIMARY, size(px(200.0), px(36.0)), 2.0);
    win_in.draw(&input_view, &mut ui_app);
    win_in.focus(&focus_handle, &mut ui_app);
    // Move cursor to Home, then Shift+Right 5 times to select "Hello".
    let send_key = |win: &mut Window, app: &mut App, name: &str, mods: Modifiers| {
        win.handle_platform_event(
            &PlatformEvent::Key {
                window_id: WindowId::PRIMARY,
                keycode: key_name_to_keycode(name).expect("keycode"),
                physical_keycode: 0,
                unicode: None,
                location: KeyLocation::Unspecified,
                pressed: true,
                echo: false,
                modifiers: mods,
            },
            app,
        );
    };
    send_key(&mut win_in, &mut ui_app, "home", Modifiers::empty());
    for _ in 0..5 {
        send_key(&mut win_in, &mut ui_app, "right", Modifiers::SHIFT);
    }
    assert_eq!(input_state.read(&ui_app).selected_text(), "Hello");
    win_in.draw(&input_view, &mut ui_app);

    let glyphs_2x = win_in.scene().monochrome_sprites();
    assert!(
        glyphs_2x.len() >= 10,
        "TextInput should paint all non-space glyphs, got {}",
        glyphs_2x.len()
    );
    assert!(
        glyphs_2x
            .iter()
            .all(|sp| (sp.glyph_scale - 2.0).abs() < 1e-4),
        "TextInput glyphs must record glyph_scale=2.0"
    );
    assert!(
        glyphs_2x
            .iter()
            .all(|sp| matches!(sp.source, MonochromeSource::Glyph { font_size: 28, .. })),
        "TextInput 14px glyphs at 2x must request 28px physical rasterization"
    );

    let sel_color = rgb(0x3b82f6).to_array();
    let caret_color = rgb(0xf8fafc).to_array();
    let sel_quad = win_in
        .scene()
        .quads()
        .iter()
        .find(|q| q.background == sel_color)
        .expect("selection quad");
    let caret_quad = win_in
        .scene()
        .quads()
        .iter()
        .find(|q| q.background == caret_color)
        .expect("caret quad");

    // Selection covers "Hello" (bytes 0..5); caret sits at end of "Hello" (x == sel_quad.right),
    // between the 5th glyph ('o') and the next glyph ('H' of "HiDPI").
    let sel_right = sel_quad.bounds.x + sel_quad.bounds.width;
    assert!(
        (caret_quad.bounds.x - sel_right).abs() < 1.0,
        "caret x ({}) must align with selection end ({sel_right})",
        caret_quad.bounds.x
    );
    let glyph_o_x = glyphs_2x[4].bounds.x;
    let glyph_h2_x = glyphs_2x[5].bounds.x;
    assert!(
        caret_quad.bounds.x > glyph_o_x && caret_quad.bounds.x <= glyph_h2_x,
        "caret x ({}) must fall between 'o' ({glyph_o_x}) and 'H' ({glyph_h2_x})",
        caret_quad.bounds.x
    );
    // Render the TextInput scene offscreen at 2x to confirm GPU submission works cleanly.
    let _ = gl
        .render_scene_with_text_to_rgba(win_in.scene(), engine, 400, 72, 2.0, WHITE)
        .expect("render TextInput@2x");
}

#[test]
fn golden_text() {
    let Some(mut gl) = renderer() else { return };
    let app = PlatformApp::new(PlatformConfig {
        backend: Backend::Headless,
        accessibility_mode: AccessibilityMode::Disabled,
        title: "golden_render".to_string(),
        width: 64,
        height: 64,
        ..Default::default()
    })
    .expect("headless PlatformApp");
    let mut engine = app.text_engine();

    let load = |engine: &mut TextEngine, path: Option<PathBuf>, label: &str| {
        let Some(path) = path else {
            eprintln!("golden_text: skipping {label} (font not found)");
            return None;
        };
        Some(
            engine
                .load_font_file(&path)
                .unwrap_or_else(|e| panic!("load {label} font {}: {e}", path.display())),
        )
    };
    let latin = load(
        &mut engine,
        find_noto_font(NotoFont::Latin).ok().flatten(),
        "Latin",
    );
    let arabic = load(
        &mut engine,
        find_noto_font(NotoFont::Arabic).ok().flatten(),
        "Arabic",
    );
    let cjk = load(&mut engine, cjk_font(), "CJK");
    let emoji = load(&mut engine, emoji_font(), "emoji");

    let mut lines = Vec::new();
    if let Some(latin) = latin {
        lines.push(TextLine {
            name: "text_latin",
            spans: vec![("Hamburgefonstiv 0123 AV.", latin)],
            direction: TextDirection::Ltr,
            color: INK,
        });
        lines.push(TextLine {
            name: "text_latin_light",
            spans: vec![("Light on dark: ilj 1/2", latin)],
            direction: TextDirection::Ltr,
            color: WHITE,
        });
        if let Some(cjk) = cjk {
            lines.push(TextLine {
                name: "text_cjk_mixed",
                spans: vec![("Mix ", latin), ("漢字かなカナ", cjk), (" ok", latin)],
                direction: TextDirection::Ltr,
                color: INK,
            });
        }
    }
    if let Some(arabic) = arabic {
        lines.push(TextLine {
            name: "text_arabic_rtl",
            spans: vec![("مرحبا بالعالم ١٢٣", arabic)],
            direction: TextDirection::Rtl,
            color: INK,
        });
    }
    if let Some(emoji) = emoji {
        lines.push(TextLine {
            name: "text_emoji",
            spans: vec![("🙂👍🎉", emoji)],
            direction: TextDirection::Ltr,
            color: INK,
        });
    }
    if lines.is_empty() {
        eprintln!("golden_text: no fonts found; skipping all text goldens");
        return;
    }

    let mut suite = GoldenSuite::default();
    let logical = (120.0, 24.0);
    for line in &lines {
        for scale in SCALES {
            let mut scene = Scene::new();
            if line.color == WHITE {
                scene.insert_quad(
                    Rect::new(0.0, 0.0, logical.0, logical.1),
                    INK,
                    [0.0; 4],
                    Corners::ZERO,
                    Edges::ZERO,
                );
            }
            // Fractional pen origin exercises glyph placement on the physical pixel grid.
            insert_text_line(&engine, &mut scene, line, 13.0, scale, (4.3, 17.6));
            let (w, h) = physical(logical, scale);
            let rgba = gl
                .render_scene_with_text_to_rgba(&scene, &engine, w, h, scale, WHITE)
                .unwrap_or_else(|e| panic!("render {}@{scale}: {e}", line.name));
            if line.name == "text_emoji" {
                assert_emoji_ink_fits_font_size(&rgba, w, h, 13.0 * scale, line.spans[0].0);
            }
            suite.check(&format!("{}@{}x", line.name, scale_tag(scale)), w, h, &rgba);
        }
    }
    if let Some(latin) = latin {
        fidelity_glyphs_snap_to_pixel_grid(&mut gl, &engine, latin);
        fidelity_window_ui_text_hidpi(&mut gl, &app, &engine, latin, emoji);
    }
    suite.finish();
    finish_fidelity();
    drop(gl);
    drop(engine);
    drop(app);
}

// ---------------------------------------------------------------------------------------------
// Fidelity against independent references
// ---------------------------------------------------------------------------------------------

/// Reference raster drawn with tiny-skia at physical resolution over an opaque white background.
fn skia_render(
    w: u32,
    h: u32,
    scale: f32,
    draw: impl FnOnce(&mut tiny_skia::Pixmap, tiny_skia::Transform),
) -> Vec<u8> {
    let mut pixmap = tiny_skia::Pixmap::new(w, h).expect("pixmap");
    pixmap.fill(tiny_skia::Color::WHITE);
    draw(&mut pixmap, tiny_skia::Transform::from_scale(scale, scale));
    // Opaque background: premultiplied == straight.
    pixmap.data().to_vec()
}

fn skia_paint(c: [f32; 4]) -> tiny_skia::Paint<'static> {
    let mut paint = tiny_skia::Paint::default();
    paint.set_color(tiny_skia::Color::from_rgba(c[0], c[1], c[2], c[3]).expect("color"));
    paint.anti_alias = true;
    paint
}

/// Rounded rectangle path with per-corner radii clamped like GPUI (`min(r, min(w, h) / 2)`).
fn skia_rrect(r: Rect, radii: Corners) -> tiny_skia::Path {
    const K: f32 = 0.552_284_8;
    let max_r = r.width.min(r.height) * 0.5;
    let [tl, tr, br, bl] = radii.to_array().map(|v| v.clamp(0.0, max_r));
    let (x0, y0, x1, y1) = (r.x, r.y, r.x + r.width, r.y + r.height);
    let mut pb = tiny_skia::PathBuilder::new();
    pb.move_to(x0 + tl, y0);
    pb.line_to(x1 - tr, y0);
    pb.cubic_to(x1 - tr + tr * K, y0, x1, y0 + tr - tr * K, x1, y0 + tr);
    pb.line_to(x1, y1 - br);
    pb.cubic_to(x1, y1 - br + br * K, x1 - br + br * K, y1, x1 - br, y1);
    pb.line_to(x0 + bl, y1);
    pb.cubic_to(x0 + bl - bl * K, y1, x0, y1 - bl + bl * K, x0, y1 - bl);
    pb.line_to(x0, y0 + tl);
    pb.cubic_to(x0, y0 + tl - tl * K, x0 + tl - tl * K, y0, x0 + tl, y0);
    pb.close();
    pb.finish().expect("rrect path")
}

thread_local! {
    static FIDELITY_FAILURES: std::cell::RefCell<Vec<String>> = const { std::cell::RefCell::new(Vec::new()) };
}

/// Fails the current test if any [`assert_close_to_reference`] call on this thread failed.
fn finish_fidelity() {
    let failures = FIDELITY_FAILURES.with(|f| std::mem::take(&mut *f.borrow_mut()));
    assert!(
        failures.is_empty(),
        "renderer deviates from its independent reference (actual/reference/diff PNGs in {}):\n  {}",
        failures_dir().join("fidelity").display(),
        failures.join("\n  ")
    );
}

/// Compares `actual` with an independent `reference`, writing both plus a diff on failure.
/// `strict_delta` is the AA quantization slack of the reference rasterizer; the case fails when
/// more than `max_fraction` of pixels exceed it or the mean channel error exceeds `max_mean`.
#[allow(clippy::too_many_arguments)]
fn assert_close_to_reference(
    name: &str,
    w: u32,
    h: u32,
    actual: &[u8],
    reference: &[u8],
    strict_delta: u8,
    max_fraction: f64,
    max_mean: f64,
) -> DiffStats {
    let stats = diff_stats(actual, reference, strict_delta);
    eprintln!(
        "fidelity {name}: {} px > {strict_delta} ({:.3}%), max delta {}, mean {:.3}",
        stats.differing,
        stats.fraction() * 100.0,
        stats.max_delta,
        stats.mean_abs
    );
    if stats.fraction() > max_fraction || stats.mean_abs > max_mean {
        let dir = failures_dir().join("fidelity");
        write_png(&dir.join(format!("{name}.actual.png")), w, h, actual);
        write_png(&dir.join(format!("{name}.reference.png")), w, h, reference);
        write_png(
            &dir.join(format!("{name}.diff.png")),
            w,
            h,
            &diff_image(actual, reference, strict_delta),
        );
        FIDELITY_FAILURES.with(|f| {
            f.borrow_mut().push(format!(
                "{name}: {} px > {strict_delta} ({:.3}% > {:.3}%), max delta {}, mean {:.3} (limit {max_mean})",
                stats.differing,
                stats.fraction() * 100.0,
                max_fraction * 100.0,
                stats.max_delta,
                stats.mean_abs,
            ))
        });
    }
    stats
}

/// Quad edges, corners and borders match tiny-skia coverage at every scale factor, so the AA
/// ramp stays one physical pixel wide instead of one logical pixel.
#[test]
fn fidelity_quads_match_tiny_skia() {
    let Some(mut gl) = renderer() else { return };
    let logical = (80.0, 60.0);
    let fills = [
        (
            Rect::new(5.3, 4.6, 30.0, 20.0),
            corners(0.0, 6.0, 12.0, 3.0),
            BLUE,
        ),
        (Rect::new(42.25, 5.0, 31.5, 21.7), Corners::all(9.0), RED),
        (Rect::new(5.0, 31.4, 24.0, 24.0), Corners::all(12.0), GREEN),
        (Rect::new(36.6, 32.0, 38.0, 1.0), Corners::ZERO, INK),
        (Rect::new(36.0, 38.5, 38.0, 14.3), Corners::ZERO, AMBER),
    ];
    // Bordered quads with opaque fill: border = outer minus inner rounded rect.
    let borders = [(Rect::new(36.0, 38.5, 38.0, 14.3), Corners::all(5.0), 2.0)];
    for scale in SCALES {
        let mut scene = Scene::new();
        for (r, c, col) in fills {
            scene.insert_quad(r, col, [0.0; 4], c, Edges::ZERO);
        }
        for (r, c, bw) in borders {
            scene.insert_quad(r, AMBER, INK, c, Edges::all(bw));
        }
        let (w, h) = physical(logical, scale);
        let actual = gl
            .render_scene_to_rgba(&scene, w, h, scale, WHITE)
            .expect("render");
        let reference = skia_render(w, h, scale, |pm, t| {
            for (r, c, col) in fills {
                pm.fill_path(
                    &skia_rrect(r, c),
                    &skia_paint(col),
                    tiny_skia::FillRule::Winding,
                    t,
                    None,
                );
            }
            for (r, c, bw) in borders {
                pm.fill_path(
                    &skia_rrect(r, c),
                    &skia_paint(INK),
                    tiny_skia::FillRule::Winding,
                    t,
                    None,
                );
                let inner = Rect::new(r.x + bw, r.y + bw, r.width - 2.0 * bw, r.height - 2.0 * bw);
                let ic = Corners::all((c.top_left - bw).max(0.0));
                pm.fill_path(
                    &skia_rrect(inner, ic),
                    &skia_paint(AMBER),
                    tiny_skia::FillRule::Winding,
                    t,
                    None,
                );
            }
        });
        assert_close_to_reference(
            &format!("quads@{}x", scale_tag(scale)),
            w,
            h,
            &actual,
            &reference,
            32,
            0.002,
            0.6,
        );
    }
    finish_fidelity();
}

/// Exact area coverage of each physical pixel by axis-aligned logical rectangles, composited
/// over `base` (top-down RGBA8, opaque).
fn composite_exact_rects(base: &mut [u8], w: u32, h: u32, scale: f32, rects: &[(Rect, [f32; 4])]) {
    for py in 0..h {
        for pxl in 0..w {
            let i = ((py * w + pxl) * 4) as usize;
            for (r, color) in rects {
                let ox =
                    ((r.x + r.width) * scale).min(pxl as f32 + 1.0) - (r.x * scale).max(pxl as f32);
                let oy =
                    ((r.y + r.height) * scale).min(py as f32 + 1.0) - (r.y * scale).max(py as f32);
                let cov = ox.max(0.0) * oy.max(0.0) * color[3];
                for c in 0..3 {
                    let dst = f32::from(base[i + c]) / 255.0;
                    base[i + c] = ((dst + (color[c] - dst) * cov) * 255.0).round() as u8;
                }
            }
        }
    }
}

/// Straight underlines cover exactly a `thickness`-tall rectangle centred in their bounds.
#[test]
fn fidelity_underlines_match_exact_coverage() {
    let Some(mut gl) = renderer() else { return };
    let logical = (60.0, 24.0);
    let lines = [
        (Rect::new(4.0, 4.0, 52.0, 2.0), 1.0f32),
        (Rect::new(4.3, 10.4, 52.0, 3.0), 2.0),
    ];
    for scale in SCALES {
        let mut scene = Scene::new();
        for (r, t) in lines {
            scene.insert_underline(r, INK, t, false);
        }
        let (w, h) = physical(logical, scale);
        let actual = gl
            .render_scene_to_rgba(&scene, w, h, scale, WHITE)
            .expect("render");
        let mut reference = vec![255u8; (w * h * 4) as usize];
        let rects: Vec<(Rect, [f32; 4])> = lines
            .iter()
            .map(|(r, t)| {
                (
                    Rect::new(r.x, r.y + r.height * 0.5 - t * 0.5, r.width, *t),
                    INK,
                )
            })
            .collect();
        composite_exact_rects(&mut reference, w, h, scale, &rects);
        assert_close_to_reference(
            &format!("underlines@{}x", scale_tag(scale)),
            w,
            h,
            &actual,
            &reference,
            4,
            0.0,
            0.3,
        );
    }
    finish_fidelity();
}

fn srgb_to_linear(c: f32) -> f32 {
    if c < 0.04045 {
        c / 12.92
    } else {
        ((c + 0.055) / 1.055).powf(2.4)
    }
}

fn linear_to_srgb(c: f32) -> f32 {
    let c = c.max(0.0);
    if c < 0.003_130_8 {
        c * 12.92
    } else {
        1.055 * c.powf(1.0 / 2.4) - 0.055
    }
}

fn srgb_to_oklab(c: [f32; 3]) -> [f32; 3] {
    let [r, g, b] = c.map(srgb_to_linear);
    let l = (0.412_221_46 * r + 0.536_332_55 * g + 0.051_445_995 * b).cbrt();
    let m = (0.211_903_5 * r + 0.680_699_5 * g + 0.107_396_96 * b).cbrt();
    let s = (0.088_302_46 * r + 0.281_718_85 * g + 0.629_978_7 * b).cbrt();
    [
        0.210_454_26 * l + 0.793_617_8 * m - 0.004_072_047 * s,
        1.977_998_5 * l - 2.428_592_2 * m + 0.450_593_7 * s,
        0.025_904_037 * l + 0.782_771_77 * m - 0.808_675_77 * s,
    ]
}

fn oklab_to_srgb(c: [f32; 3]) -> [f32; 3] {
    let l = (c[0] + 0.396_337_78 * c[1] + 0.215_803_76 * c[2]).powi(3);
    let m = (c[0] - 0.105_561_346 * c[1] - 0.063_854_17 * c[2]).powi(3);
    let s = (c[0] - 0.089_484_18 * c[1] - 1.291_485_5 * c[2]).powi(3);
    [
        4.076_741_7 * l - 3.307_711_6 * m + 0.230_969_94 * s,
        -1.268_438 * l + 2.609_757_4 * m - 0.341_319_38 * s,
        -0.004_196_086_3 * l - 0.703_418_6 * m + 1.707_614_7 * s,
    ]
    .map(linear_to_srgb)
}

/// CSS `linear-gradient` colour at `t`: premultiplied interpolation in sRGB or Oklab.
fn css_gradient_color(c0: [f32; 4], c1: [f32; 4], t: f32, space: GradientColorSpace) -> [f32; 4] {
    let a = c0[3] + (c1[3] - c0[3]) * t;
    if a <= 1e-6 {
        return [0.0; 4];
    }
    let to_space = |c: [f32; 4]| -> [f32; 3] {
        match space {
            GradientColorSpace::Srgb => [c[0], c[1], c[2]],
            GradientColorSpace::Oklab => srgb_to_oklab([c[0], c[1], c[2]]),
        }
    };
    let (p0, p1) = (
        to_space(c0).map(|v| v * c0[3]),
        to_space(c1).map(|v| v * c1[3]),
    );
    let mixed = [0, 1, 2].map(|i| (p0[i] + (p1[i] - p0[i]) * t) / a);
    let rgb = match space {
        GradientColorSpace::Srgb => mixed,
        GradientColorSpace::Oklab => oklab_to_srgb(mixed),
    };
    [rgb[0], rgb[1], rgb[2], a]
}

/// Gradients follow CSS `linear-gradient`: stop positions along the gradient line, sRGB or Oklab
/// interpolation, and premultiplied alpha so fading to transparent never darkens.
/// Exact Gaussian-blurred rectangle (separable erf form) with `sigma = blur_radius` (GPUI).
fn blurred_rect_alpha(x: f32, y: f32, r: Rect, sigma: f32) -> f32 {
    fn erf(x: f64) -> f64 {
        // Abramowitz-Stegun 7.1.26 (|error| < 1.5e-7).
        let t = 1.0 / (1.0 + 0.327_591_1 * x.abs());
        let y = 1.0
            - (((((1.061_405_429 * t - 1.453_152_027) * t) + 1.421_413_741) * t - 0.284_496_736)
                * t
                + 0.254_829_592)
                * t
                * (-x * x).exp();
        if x >= 0.0 { y } else { -y }
    }
    let s = f64::from(sigma) * std::f64::consts::SQRT_2;
    let fx = 0.5 * (erf((f64::from(x - r.x)) / s) - erf((f64::from(x - r.x - r.width)) / s));
    let fy = 0.5 * (erf((f64::from(y - r.y)) / s) - erf((f64::from(y - r.y - r.height)) / s));
    (fx * fy) as f32
}

/// Square-cornered drop shadows match the exact Gaussian convolution of the rectangle, and a
/// zero-blur shadow matches the exact area coverage of the hard rectangle.
#[test]
fn fidelity_shadows_match_gaussian() {
    let Some(mut gl) = renderer() else { return };
    let logical = (90.0, 50.0);
    let shadows = [
        (Rect::new(8.0, 10.0, 20.0, 24.0), 3.0f32),
        (Rect::new(46.0, 12.0, 30.0, 20.0), 8.0),
    ];
    let hard = Rect::new(36.3, 40.4, 12.0, 6.0);
    let color = [0.0, 0.0, 0.0, 0.8];
    for scale in SCALES {
        let mut scene = Scene::new();
        for (r, sigma) in shadows {
            scene.insert_shadow(r, Corners::ZERO, color, sigma);
        }
        scene.insert_shadow(hard, Corners::ZERO, color, 0.0);
        let (w, h) = physical(logical, scale);
        let actual = gl
            .render_scene_to_rgba(&scene, w, h, scale, WHITE)
            .expect("render");
        let mut reference = vec![255u8; (w * h * 4) as usize];
        composite_exact_rects(&mut reference, w, h, scale, &[(hard, color)]);
        for py in 0..h {
            for pxl in 0..w {
                let (lx, ly) = ((pxl as f32 + 0.5) / scale, (py as f32 + 0.5) / scale);
                let mut keep = 1.0f32;
                for (r, sigma) in shadows {
                    keep *= 1.0 - color[3] * blurred_rect_alpha(lx, ly, r, sigma);
                }
                let i = ((py * w + pxl) * 4) as usize;
                for c in 0..3 {
                    reference[i + c] = (f32::from(reference[i + c]) * keep).round() as u8;
                }
            }
        }
        assert_close_to_reference(
            &format!("shadows@{}x", scale_tag(scale)),
            w,
            h,
            &actual,
            &reference,
            6,
            0.002,
            0.6,
        );
    }
    finish_fidelity();
}

#[test]
fn fidelity_gradients_match_css() {
    let Some(mut gl) = renderer() else { return };
    let logical = (88.0, 52.0);
    // (rect, angle, space, c0, p0, c1, p1); rects are integer-aligned at every scale.
    let cases = [
        (
            Rect::new(4.0, 4.0, 40.0, 10.0),
            90.0,
            GradientColorSpace::Srgb,
            BLUE,
            0.0,
            RED,
            1.0,
        ),
        (
            Rect::new(46.0, 4.0, 38.0, 10.0),
            90.0,
            GradientColorSpace::Oklab,
            BLUE,
            0.0,
            RED,
            1.0,
        ),
        (
            Rect::new(4.0, 18.0, 40.0, 10.0),
            90.0,
            GradientColorSpace::Srgb,
            RED,
            0.0,
            [0.0; 4],
            1.0,
        ),
        (
            Rect::new(46.0, 18.0, 38.0, 10.0),
            90.0,
            GradientColorSpace::Oklab,
            BLUE,
            0.0,
            [0.0, 0.0, 0.0, 0.0],
            1.0,
        ),
        (
            Rect::new(4.0, 32.0, 80.0, 16.0),
            180.0,
            GradientColorSpace::Oklab,
            AMBER,
            0.25,
            [0.15, 0.65, 0.35, 0.4],
            0.75,
        ),
    ];
    for scale in SCALES {
        let mut scene = Scene::new();
        for (r, angle, space, c0, p0, c1, p1) in cases {
            scene.insert_quad_ex(
                r,
                gradient(angle, space, c0, p0, c1, p1),
                [0.0; 4],
                Corners::ZERO,
                Edges::ZERO,
                BorderStyle::Solid,
            );
        }
        let (w, h) = physical(logical, scale);
        let actual = gl
            .render_scene_to_rgba(&scene, w, h, scale, WHITE)
            .expect("render");
        let mut reference = vec![255u8; (w * h * 4) as usize];
        for (r, angle, space, c0, p0, c1, p1) in cases {
            for py in 0..h {
                for pxl in 0..w {
                    let (lx, ly) = ((pxl as f32 + 0.5) / scale, (py as f32 + 0.5) / scale);
                    if lx < r.x || lx > r.x + r.width || ly < r.y || ly > r.y + r.height {
                        continue;
                    }
                    let along = if angle == 90.0 {
                        (lx - r.x) / r.width
                    } else {
                        (ly - r.y) / r.height
                    };
                    let t = ((along - p0) / (p1 - p0)).clamp(0.0, 1.0);
                    let c = css_gradient_color(c0, c1, t, space);
                    let i = ((py * w + pxl) * 4) as usize;
                    for k in 0..3 {
                        let dst = f32::from(reference[i + k]) / 255.0;
                        reference[i + k] = ((dst + (c[k] - dst) * c[3]) * 255.0).round() as u8;
                    }
                }
            }
        }
        assert_close_to_reference(
            &format!("gradients@{}x", scale_tag(scale)),
            w,
            h,
            &actual,
            &reference,
            3,
            0.0,
            0.6,
        );
    }
    finish_fidelity();
}

/// Filled and stroked vector paths match tiny-skia for the same geometry.
#[test]
fn fidelity_paths_match_tiny_skia() {
    let Some(mut gl) = renderer() else { return };
    let logical = (80.0, 48.0);
    for scale in SCALES {
        let mut scene = Scene::new();
        let mut circle = PathBuilder::fill();
        circle.circle(point(px(20.3), px(20.6)), px(14.0));
        scene.insert_path_triangles(circle.build().expect("circle").vertices(), BLUE);
        let mut tri = PathBuilder::fill();
        tri.move_to(point(px(42.0), px(6.0)));
        tri.line_to(point(px(74.0), px(10.5)));
        tri.line_to(point(px(50.0), px(36.0)));
        tri.close();
        scene.insert_path_triangles(tri.build().expect("tri").vertices(), RED);
        // Even-odd ring in a translucent colour: hole edges must anti-alias into the hole and
        // the fringe must not double-blend over the interior.
        let mut ring = PathBuilder::fill().with_style(gedk::PathStyle::Fill(
            gedk::FillOptions {
                fill_rule: gedk::FillRule::EvenOdd,
            },
        ));
        ring.circle(point(px(62.4), px(30.3)), px(9.0));
        ring.circle(point(px(62.4), px(30.3)), px(4.5));
        scene.insert_path_triangles(
            ring.build().expect("ring").vertices(),
            [0.15, 0.65, 0.35, 0.6],
        );
        let mut stroke = PathBuilder::stroke(px(2.0));
        stroke.move_to(point(px(6.0), px(42.3)));
        stroke.line_to(point(px(74.0), px(40.0)));
        scene.insert_path_triangles(stroke.build().expect("stroke").vertices(), INK);

        let (w, h) = physical(logical, scale);
        let actual = gl
            .render_scene_to_rgba(&scene, w, h, scale, WHITE)
            .expect("render");
        let reference = skia_render(w, h, scale, |pm, t| {
            let c = tiny_skia::PathBuilder::from_circle(20.3, 20.6, 14.0).expect("circle");
            pm.fill_path(&c, &skia_paint(BLUE), tiny_skia::FillRule::Winding, t, None);
            let mut pb = tiny_skia::PathBuilder::new();
            pb.move_to(42.0, 6.0);
            pb.line_to(74.0, 10.5);
            pb.line_to(50.0, 36.0);
            pb.close();
            pm.fill_path(
                &pb.finish().expect("tri"),
                &skia_paint(RED),
                tiny_skia::FillRule::Winding,
                t,
                None,
            );
            let mut pb = tiny_skia::PathBuilder::new();
            pb.push_circle(62.4, 30.3, 9.0);
            pb.push_circle(62.4, 30.3, 4.5);
            pm.fill_path(
                &pb.finish().expect("ring"),
                &skia_paint([0.15, 0.65, 0.35, 0.6]),
                tiny_skia::FillRule::EvenOdd,
                t,
                None,
            );
            let mut pb = tiny_skia::PathBuilder::new();
            pb.move_to(6.0, 42.3);
            pb.line_to(74.0, 40.0);
            let stroke = tiny_skia::Stroke {
                width: 2.0,
                ..Default::default()
            };
            pm.stroke_path(
                &pb.finish().expect("line"),
                &skia_paint(INK),
                &stroke,
                t,
                None,
            );
        });
        assert_close_to_reference(
            &format!("paths@{}x", scale_tag(scale)),
            w,
            h,
            &actual,
            &reference,
            32,
            0.004,
            1.0,
        );
    }
    finish_fidelity();
    finish_fidelity();
}

/// Scaled images filter in premultiplied space (as browsers do): colour next to transparent
/// texels keeps its hue instead of fading through the transparent texels' RGB (dark fringes).
#[test]
fn fidelity_scaled_images_filter_premultiplied() {
    let Some(mut gl) = renderer() else { return };
    let (iw, ih, img) = sample_image();
    let image = gl
        .register_rgba_image(iw, ih, &img)
        .expect("register image");
    let logical = (80.0, 56.0);
    // (bounds, uv crop) with integer-aligned bounds at every scale.
    let sprites = [
        (Rect::new(4.0, 4.0, 48.0, 48.0), [0.0, 0.0, 1.0, 1.0]),
        (Rect::new(56.0, 4.0, 20.0, 20.0), [0.0, 0.0, 0.5, 0.5]),
    ];
    let texel = |x: i32, y: i32| -> [f32; 4] {
        let (x, y) = (
            x.clamp(0, iw as i32 - 1) as u32,
            y.clamp(0, ih as i32 - 1) as u32,
        );
        let i = ((y * iw + x) * 4) as usize;
        let a = f32::from(img[i + 3]) / 255.0;
        [0, 1, 2]
            .map(|c| f32::from(img[i + c]) / 255.0 * a)
            .into_iter()
            .chain([a])
            .collect::<Vec<_>>()
            .try_into()
            .unwrap()
    };
    for scale in SCALES {
        let mut scene = Scene::new();
        for (r, uv) in sprites {
            let tile = AtlasTile {
                u0: uv[0],
                v0: uv[1],
                u1: uv[2],
                v1: uv[3],
            };
            scene.insert_polychrome_sprite_ex(
                r,
                PolychromeSource::Image(image),
                Corners::ZERO,
                1.0,
                false,
                Some(tile),
            );
        }
        let (w, h) = physical(logical, scale);
        let actual = gl
            .render_scene_to_rgba(&scene, w, h, scale, WHITE)
            .expect("render");
        let mut reference = vec![255u8; (w * h * 4) as usize];
        for (r, uv) in sprites {
            for py in 0..h {
                for pxl in 0..w {
                    let (lx, ly) = ((pxl as f32 + 0.5) / scale, (py as f32 + 0.5) / scale);
                    if lx < r.x || lx > r.x + r.width || ly < r.y || ly > r.y + r.height {
                        continue;
                    }
                    let u = uv[0] + (lx - r.x) / r.width * (uv[2] - uv[0]);
                    let v = uv[1] + (ly - r.y) / r.height * (uv[3] - uv[1]);
                    let (sx, sy) = (u * iw as f32 - 0.5, v * ih as f32 - 0.5);
                    let (x0, y0) = (sx.floor(), sy.floor());
                    let (fx, fy) = (sx - x0, sy - y0);
                    let (x0, y0) = (x0 as i32, y0 as i32);
                    let lerp = |a: [f32; 4], b: [f32; 4], t: f32| {
                        [0, 1, 2, 3].map(|c| a[c] + (b[c] - a[c]) * t)
                    };
                    let top = lerp(texel(x0, y0), texel(x0 + 1, y0), fx);
                    let bottom = lerp(texel(x0, y0 + 1), texel(x0 + 1, y0 + 1), fx);
                    let p = lerp(top, bottom, fy);
                    let i = ((py * w + pxl) * 4) as usize;
                    for c in 0..3 {
                        reference[i + c] = ((p[c] + (1.0 - p[3])) * 255.0).round() as u8;
                    }
                }
            }
        }
        assert_close_to_reference(
            &format!("images@{}x", scale_tag(scale)),
            w,
            h,
            &actual,
            &reference,
            3,
            0.0,
            0.3,
        );
    }
    finish_fidelity();
}
