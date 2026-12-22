//! Batched 2D Scene primitives and draw-order batcher (no GL dependencies).

use crate::bounds_tree::BoundsTree;
use crate::text::{FontId, ShapedGlyph};
use crate::types::Rect;

/// Monotonic stacking order assigned to every primitive inserted into a [`Scene`].
pub type DrawOrder = u32;

/// Handle to a monochrome alpha-mask sprite (e.g., an icon) registered on [`crate::Renderer2D`].
#[derive(Debug, Copy, Clone, PartialEq, Eq, Hash)]
pub struct SpriteId(pub u64);

/// Handle to a polychrome RGBA8 image registered on [`crate::Renderer2D`].
#[derive(Debug, Copy, Clone, PartialEq, Eq, Hash)]
pub struct ImageId(pub u64);

/// Normalized `[0, 1]` UV bounds inside an atlas texture.
#[derive(Debug, Copy, Clone, PartialEq, Default)]
pub struct AtlasTile {
    pub u0: f32,
    pub v0: f32,
    pub u1: f32,
    pub v1: f32,
}

/// 2D affine transformation matrix (`rotation_scale * p + translation`) for sprite rendering.
#[derive(Debug, Copy, Clone, PartialEq)]
pub struct TransformationMatrix {
    /// Row-major 2x2 rotation/scale matrix `[[m00, m01], [m10, m11]]`.
    pub rotation_scale: [[f32; 2]; 2],
    /// 2D translation in scene coordinates.
    pub translation: [f32; 2],
}

impl TransformationMatrix {
    pub const IDENTITY: Self = Self {
        rotation_scale: [[1.0, 0.0], [0.0, 1.0]],
        translation: [0.0, 0.0],
    };

    pub const fn unit() -> Self {
        Self::IDENTITY
    }

    pub const fn translate(tx: f32, ty: f32) -> Self {
        Self {
            rotation_scale: [[1.0, 0.0], [0.0, 1.0]],
            translation: [tx, ty],
        }
    }

    pub const fn scale(sx: f32, sy: f32) -> Self {
        Self {
            rotation_scale: [[sx, 0.0], [0.0, sy]],
            translation: [0.0, 0.0],
        }
    }

    pub fn rotate(angle_radians: f32) -> Self {
        let (sin, cos) = angle_radians.sin_cos();
        Self {
            rotation_scale: [[cos, -sin], [sin, cos]],
            translation: [0.0, 0.0],
        }
    }

    pub fn rotate_around(center_x: f32, center_y: f32, angle_radians: f32) -> Self {
        let (sin, cos) = angle_radians.sin_cos();
        let tx = center_x - (cos * center_x - sin * center_y);
        let ty = center_y - (sin * center_x + cos * center_y);
        Self {
            rotation_scale: [[cos, -sin], [sin, cos]],
            translation: [tx, ty],
        }
    }

    pub fn compose(self, other: Self) -> Self {
        let a = self.rotation_scale;
        let b = other.rotation_scale;
        let rs = [
            [
                a[0][0] * b[0][0] + a[0][1] * b[1][0],
                a[0][0] * b[0][1] + a[0][1] * b[1][1],
            ],
            [
                a[1][0] * b[0][0] + a[1][1] * b[1][0],
                a[1][0] * b[0][1] + a[1][1] * b[1][1],
            ],
        ];
        let t = [
            a[0][0] * other.translation[0] + a[0][1] * other.translation[1] + self.translation[0],
            a[1][0] * other.translation[0] + a[1][1] * other.translation[1] + self.translation[1],
        ];
        Self {
            rotation_scale: rs,
            translation: t,
        }
    }
}

impl Default for TransformationMatrix {
    fn default() -> Self {
        Self::IDENTITY
    }
}

/// Border rendering style for [`Quad`] primitives.
#[derive(Debug, Copy, Clone, PartialEq, Eq, Default)]
pub enum BorderStyle {
    #[default]
    Solid,
    Dashed,
}

/// Interpolation color space for linear gradient backgrounds.
#[derive(Debug, Copy, Clone, PartialEq, Eq, Default)]
pub enum GradientColorSpace {
    #[default]
    Srgb,
    Oklab,
}

/// One color stop inside a [`QuadBackground::LinearGradient`].
#[derive(Debug, Copy, Clone, PartialEq)]
pub struct GradientStop {
    pub color: [f32; 4],
    pub percentage: f32,
}

/// Fill style for [`Quad`] and [`PathPaint`] primitives.
#[derive(Debug, Copy, Clone, PartialEq)]
pub enum QuadBackground {
    Solid([f32; 4]),
    LinearGradient {
        angle_deg: f32,
        color_space: GradientColorSpace,
        stops: [GradientStop; 2],
    },
    PatternSlash {
        color: [f32; 4],
        width: f32,
        interval: f32,
    },
    Checkerboard {
        color: [f32; 4],
        cell_size: f32,
    },
}

impl QuadBackground {
    pub fn primary_color(&self) -> [f32; 4] {
        match *self {
            Self::Solid(c) => c,
            Self::LinearGradient { stops, .. } => stops[0].color,
            Self::PatternSlash { color, .. } | Self::Checkerboard { color, .. } => color,
        }
    }
}

impl Default for QuadBackground {
    fn default() -> Self {
        Self::Solid([0.0; 4])
    }
}

/// Logical clip rectangle applied to a primitive in the GPU fragment shader.
#[derive(Debug, Copy, Clone, PartialEq)]
pub struct ContentMask {
    pub bounds: Rect,
}

impl ContentMask {
    pub const fn new(bounds: Rect) -> Self {
        Self { bounds }
    }

    /// Practically unbounded clip mask covering the entire viewport.
    pub const fn unbounded() -> Self {
        Self {
            bounds: Rect::new(-1.0e6, -1.0e6, 2.0e6, 2.0e6),
        }
    }

    /// Returns the intersection of two clip masks (empty rect if disjoint).
    pub fn intersect(self, other: Self) -> Self {
        let x0 = self.bounds.x.max(other.bounds.x);
        let y0 = self.bounds.y.max(other.bounds.y);
        let x1 = (self.bounds.x + self.bounds.width).min(other.bounds.x + other.bounds.width);
        let y1 = (self.bounds.y + self.bounds.height).min(other.bounds.y + other.bounds.height);
        Self {
            bounds: Rect::new(x0, y0, (x1 - x0).max(0.0), (y1 - y0).max(0.0)),
        }
    }
}

impl Default for ContentMask {
    fn default() -> Self {
        Self::unbounded()
    }
}

/// Per-corner scalar values (top-left, top-right, bottom-right, bottom-left).
#[derive(Debug, Copy, Clone, PartialEq, Default)]
pub struct Corners {
    pub top_left: f32,
    pub top_right: f32,
    pub bottom_right: f32,
    pub bottom_left: f32,
}

impl Corners {
    pub const ZERO: Self = Self::all(0.0);

    pub const fn all(radius: f32) -> Self {
        Self {
            top_left: radius,
            top_right: radius,
            bottom_right: radius,
            bottom_left: radius,
        }
    }

    pub const fn to_array(self) -> [f32; 4] {
        [
            self.top_left,
            self.top_right,
            self.bottom_right,
            self.bottom_left,
        ]
    }
}

/// Per-edge scalar values (top, right, bottom, left).
#[derive(Debug, Copy, Clone, PartialEq, Default)]
pub struct Edges {
    pub top: f32,
    pub right: f32,
    pub bottom: f32,
    pub left: f32,
}

impl Edges {
    pub const ZERO: Self = Self::all(0.0);

    pub const fn all(width: f32) -> Self {
        Self {
            top: width,
            right: width,
            bottom: width,
            left: width,
        }
    }

    pub const fn to_array(self) -> [f32; 4] {
        [self.top, self.right, self.bottom, self.left]
    }
}

/// Rounded, bordered, clipped 2D quad primitive.
#[derive(Debug, Copy, Clone, PartialEq)]
pub struct Quad {
    pub order: DrawOrder,
    pub bounds: Rect,
    pub content_mask: ContentMask,
    pub background: [f32; 4],
    pub background_fill: QuadBackground,
    pub border_color: [f32; 4],
    pub corner_radii: Corners,
    pub border_widths: Edges,
    pub border_style: BorderStyle,
}

/// Soft analytical 2D Gaussian/SDF drop or inset shadow primitive.
#[derive(Debug, Copy, Clone, PartialEq)]
pub struct Shadow {
    pub order: DrawOrder,
    /// Paint area: expanded blurred extent for drop shadows, or element clip bounds for inset shadows.
    pub bounds: Rect,
    pub content_mask: ContentMask,
    /// Element corner radii (used to clip inset shadows).
    pub corner_radii: Corners,
    /// Shape silhouette being blurred (drop shadow silhouette or inset shadow hole).
    pub shape_bounds: Rect,
    /// Corner radii of `shape_bounds`.
    pub shape_corner_radii: Corners,
    pub color: [f32; 4],
    pub blur_radius: f32,
    pub inset: bool,
}

/// Solid or wavy (diagnostic squiggle) underline primitive.
#[derive(Debug, Copy, Clone, PartialEq)]
pub struct Underline {
    pub order: DrawOrder,
    pub bounds: Rect,
    pub content_mask: ContentMask,
    pub color: [f32; 4],
    pub thickness: f32,
    pub wavy: bool,
}

/// Texture source for a [`MonochromeSprite`].
#[derive(Debug, Copy, Clone, PartialEq)]
pub enum MonochromeSource {
    /// Dynamically rasterized glyph from `TextServerAdvanced`.
    Glyph {
        font_id: FontId,
        font_size: u32,
        glyph_index: i32,
        /// Offset added to `bounds.(x, y)` after glyph bitmap metrics are queried (used for shaped runs).
        apply_glyph_bearing: bool,
    },
    /// Monochrome alpha-mask icon registered on [`crate::Renderer2D`].
    Sprite(SpriteId),
    /// Direct normalized UV tile in the renderer's atlas.
    Atlas(AtlasTile),
}

/// Tinted monochrome (or subpixel LCD) atlas sprite (text glyph or icon).
#[derive(Debug, Copy, Clone, PartialEq)]
pub struct MonochromeSprite {
    pub order: DrawOrder,
    pub bounds: Rect,
    pub content_mask: ContentMask,
    pub source: MonochromeSource,
    pub color: [f32; 4],
    /// Physical-to-logical pixel scale for rasterized glyphs (`1.0` for legacy logical-pixel glyphs).
    pub glyph_scale: f32,
    /// Optional 2D affine transform (identity by default).
    pub transformation: TransformationMatrix,
    /// Apply contrast and gamma correction (enabled for text glyphs by default).
    pub contrast_gamma: bool,
    /// Render as RGB subpixel LCD coverage (using RGB atlas channels).
    pub subpixel: bool,
    /// Optional external raw RGBA8/alpha image handle when sourced outside the shared glyph atlas.
    pub external_texture: Option<ImageId>,
}

/// Texture source for a [`PolychromeSprite`].
#[derive(Debug, Copy, Clone, PartialEq)]
pub enum PolychromeSource {
    /// RGBA8 image registered on [`crate::Renderer2D`].
    Image(ImageId),
    /// Color glyph (e.g., color emoji) rasterized by `TextServerAdvanced`.
    Glyph {
        font_id: FontId,
        font_size: u32,
        glyph_index: i32,
        apply_glyph_bearing: bool,
    },
    /// Direct normalized UV tile in the renderer's atlas.
    Atlas(AtlasTile),
}

/// Full-color RGBA sprite/image with optional rounded clipping, opacity, and grayscale mode.
#[derive(Debug, Copy, Clone, PartialEq)]
pub struct PolychromeSprite {
    pub order: DrawOrder,
    pub bounds: Rect,
    pub content_mask: ContentMask,
    pub source: PolychromeSource,
    pub corner_radii: Corners,
    pub opacity: f32,
    pub grayscale: bool,
    /// Optional UV crop inside `PolychromeSource::Image` (`None` = full `[0, 1]` rect).
    pub uv_bounds: Option<AtlasTile>,
}

/// 2D logical-pixel vertex inside a tessellated vector path mesh with analytical AA metadata.
///
/// AA encoding (`aa_half_width`):
/// - `> 0.0`: analytical stroke/arc/cap SDF coverage (`d = hypot(aa_u, aa_v)`, exact box-filter
///   overlap with `[-aa_half_width, +aa_half_width]` over the physical pixel footprint).
/// - `-2.0`: filled-contour edge fringe where `aa_u` is the signed distance (logical pixels,
///   positive outside) to the true edge, box-filtered over one physical pixel.
/// - other `< 0.0`: linear coverage fringe for filled contours (`coverage = clamp(aa_u, 0.0, 1.0)`).
/// - `0.0`: solid unfeathered triangle (`coverage = 1.0`).
#[derive(Debug, Copy, Clone, PartialEq)]
pub struct PathVertex {
    pub x: f32,
    pub y: f32,
    pub aa_u: f32,
    pub aa_v: f32,
    pub aa_half_width: f32,
}

impl PathVertex {
    /// Creates a solid (hard-edged) path vertex at `(x, y)`.
    pub const fn new(x: f32, y: f32) -> Self {
        Self {
            x,
            y,
            aa_u: 0.0,
            aa_v: 0.0,
            aa_half_width: 0.0,
        }
    }

    /// Creates an analytically anti-aliased stroke/arc vertex at `(x, y)` with signed
    /// perpendicular distance `perp_dist` from the stroke centerline and `half_width > 0.0`.
    pub const fn aa_stroke(x: f32, y: f32, perp_dist: f32, half_width: f32) -> Self {
        Self {
            x,
            y,
            aa_u: perp_dist,
            aa_v: 0.0,
            aa_half_width: half_width,
        }
    }

    /// Creates an analytically anti-aliased circular cap/join vertex at `(x, y)` with local
    /// offset `(local_x, local_y)` from the cap/join center and `radius > 0.0`.
    pub const fn aa_disc(x: f32, y: f32, local_x: f32, local_y: f32, radius: f32) -> Self {
        Self {
            x,
            y,
            aa_u: local_x,
            aa_v: local_y,
            aa_half_width: radius,
        }
    }

    /// Creates a filled-contour AA fringe vertex at signed distance `signed_distance` (logical
    /// pixels, positive outside the fill) from the contour edge. A fringe spanning both sides of
    /// the edge gets exact one-physical-pixel box-filter coverage at any scale factor.
    pub const fn aa_edge(x: f32, y: f32, signed_distance: f32) -> Self {
        Self {
            x,
            y,
            aa_u: signed_distance,
            aa_v: 0.0,
            aa_half_width: -2.0,
        }
    }

    /// Creates a filled-contour AA fringe vertex with linear edge `coverage` in `[0.0, 1.0]`.
    pub const fn aa_coverage(x: f32, y: f32, coverage: f32) -> Self {
        Self {
            x,
            y,
            aa_u: coverage,
            aa_v: 0.0,
            aa_half_width: -1.0,
        }
    }
}

/// Tessellated solid-color vector path primitive referencing a contiguous triangle-list slice
/// (`vertex_start..vertex_end`, length a multiple of 3) in [`Scene::path_vertices`].
#[derive(Debug, Copy, Clone, PartialEq)]
pub struct PathMesh {
    pub order: DrawOrder,
    pub content_mask: ContentMask,
    pub color: [f32; 4],
    pub vertex_start: usize,
    pub vertex_end: usize,
}

/// Monotone quadratic Bézier curve segment for GPU Slug per-pixel winding evaluation.
///
/// Curve formula for `t in [0, 1]`: `P(t) = a * t^2 + b * t + p0`, with `P(1) = p1`,
/// in physical pixel coordinates (matching `PathTile` coordinates).
#[repr(C)]
#[derive(Debug, Copy, Clone, PartialEq)]
pub struct PathCurve {
    pub p0: [f32; 2],
    pub p1: [f32; 2],
    pub a: [f32; 2],
    pub b: [f32; 2],
    pub sign: f32,
}

/// Paint and fill-rule metadata shared by one GPU Slug tiled path.
#[derive(Debug, Copy, Clone, PartialEq)]
pub struct PathPaint {
    pub order: DrawOrder,
    /// Bounding box in physical pixels (for gradient/pattern evaluation).
    pub bounds: Rect,
    /// Clip mask in physical pixels.
    pub content_mask: Rect,
    pub background: QuadBackground,
    pub even_odd: bool,
}

/// Rectangular GPU Slug path tile referencing a slice of [`PathCurve`] entries in
/// [`Scene::path_tile_curves`]. All coordinates are in physical device pixels.
#[derive(Debug, Copy, Clone, PartialEq)]
pub struct PathTile {
    pub paint_index: usize,
    pub curve_start: usize,
    pub curve_count: usize,
    pub backdrop: i32,
    pub top_left: [f32; 2],
    pub bottom_right: [f32; 2],
    pub reference: [f32; 2],
    pub curves_top_left: [f32; 2],
    pub curves_bottom_right: [f32; 2],
}

/// Contiguous slice of same-kind primitives emitted in strict [`DrawOrder`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum PrimitiveBatch<'a> {
    Quads(&'a [Quad]),
    Shadows(&'a [Shadow]),
    Underlines(&'a [Underline]),
    MonochromeSprites(&'a [MonochromeSprite]),
    PolychromeSprites(&'a [PolychromeSprite]),
    Paths {
        meshes: &'a [PathMesh],
        vertices: &'a [PathVertex],
    },
    PathTiles {
        tiles: &'a [PathTile],
        curves: &'a [PathCurve],
        paints: &'a [PathPaint],
    },
}

#[derive(Debug, Copy, Clone, PartialEq, Eq, PartialOrd, Ord)]
#[repr(u8)]
pub(crate) enum PrimitiveKind {
    Shadow = 0,
    Quad = 1,
    Path = 2,
    PathTile = 3,
    Underline = 4,
    MonochromeSprite = 5,
    PolychromeSprite = 6,
}

#[derive(Debug, Copy, Clone, PartialEq, Eq)]
struct BatchRun {
    kind: PrimitiveKind,
    start: usize,
    end: usize,
}

/// Contiguous 20-byte color + uniform radius payload for fast-path quads (1 allocation instead of 5).
#[repr(C)]
#[derive(Copy, Clone, Debug, PartialEq)]
pub struct QuadFastPayload {
    pub r: f32,
    pub g: f32,
    pub b: f32,
    pub a: f32,
    pub radius: f32,
}

const _: () = assert!(std::mem::size_of::<QuadFastPayload>() == 20);

/// Contiguous run of fast-path solid/unbordered/uniform-radius quads inside `Scene::quads`,
/// mapped 1:1 to `soa_start .. soa_start + (end - start)` in [`QuadSoa`].
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub struct QuadFastRun {
    pub start: usize,
    pub end: usize,
    pub soa_start: usize,
}

/// Parallel Structure-of-Arrays storage for fast-path solid/unbordered/uniform-radius quads.
///
/// Only the 4 culling columns (`bx`, `by`, `bw`, `bh`) and 1 contiguous `payload` Vec are
/// allocated when masks are unbounded; `mx..mh` are lazily allocated on the first custom
/// `ContentMask`. Mixed UI scenes containing bordered or gradient quads still vector-cull
/// every contiguous solid-quad run recorded in `runs`.
#[derive(Clone, Debug, Default)]
pub struct QuadSoa {
    pub bx: Vec<f32>,
    pub by: Vec<f32>,
    pub bw: Vec<f32>,
    pub bh: Vec<f32>,
    pub mx: Vec<f32>,
    pub my: Vec<f32>,
    pub mw: Vec<f32>,
    pub mh: Vec<f32>,
    pub payload: Vec<QuadFastPayload>,
    pub runs: Vec<QuadFastRun>,
    pub has_custom_mask: bool,
}

impl QuadSoa {
    fn clear(&mut self) {
        self.bx.clear();
        self.by.clear();
        self.bw.clear();
        self.bh.clear();
        self.mx.clear();
        self.my.clear();
        self.mw.clear();
        self.mh.clear();
        self.payload.clear();
        self.runs.clear();
        self.has_custom_mask = false;
    }

    #[inline]
    fn fast_params(
        background_fill: QuadBackground,
        corner_radii: Corners,
        border_widths: Edges,
    ) -> Option<([f32; 4], f32)> {
        let QuadBackground::Solid(c) = background_fill else {
            return None;
        };
        let b = border_widths.to_array();
        if (b[0].to_bits() | b[1].to_bits() | b[2].to_bits() | b[3].to_bits()) != 0 {
            return None;
        }
        let r = corner_radii.to_array();
        let r0 = r[0].to_bits();
        if r0 == r[1].to_bits() && r0 == r[2].to_bits() && r0 == r[3].to_bits() && r[0] >= 0.0 {
            Some((c, r[0]))
        } else {
            None
        }
    }

    #[inline]
    fn is_unbounded_for(bounds: Rect, mask: Rect) -> bool {
        mask == ContentMask::unbounded().bounds
            && bounds.x >= -5.0e5
            && bounds.y >= -5.0e5
            && bounds.x + bounds.width <= 5.0e5
            && bounds.y + bounds.height <= 5.0e5
    }

    #[cold]
    fn materialize_masks(&mut self) {
        let n = self.bx.len();
        let ub = ContentMask::unbounded().bounds;
        self.mx.resize(n, ub.x);
        self.my.resize(n, ub.y);
        self.mw.resize(n, ub.width);
        self.mh.resize(n, ub.height);
        self.has_custom_mask = true;
    }

    #[inline]
    fn push_quad(
        &mut self,
        quad_idx: usize,
        bounds: Rect,
        mask: Rect,
        background_fill: QuadBackground,
        corner_radii: Corners,
        border_widths: Edges,
    ) {
        let Some((c, rad)) = Self::fast_params(background_fill, corner_radii, border_widths) else {
            return;
        };
        if !self.has_custom_mask && !Self::is_unbounded_for(bounds, mask) {
            self.materialize_masks();
        }
        let soa_idx = self.bx.len();
        self.bx.push(bounds.x);
        self.by.push(bounds.y);
        self.bw.push(bounds.width);
        self.bh.push(bounds.height);
        if self.has_custom_mask {
            self.mx.push(mask.x);
            self.my.push(mask.y);
            self.mw.push(mask.width);
            self.mh.push(mask.height);
        }
        self.payload.push(QuadFastPayload {
            r: c[0],
            g: c[1],
            b: c[2],
            a: c[3],
            radius: rad,
        });
        if let Some(last) = self.runs.last_mut()
            && last.end == quad_idx
            && last.soa_start + (last.end - last.start) == soa_idx
        {
            last.end = quad_idx + 1;
        } else {
            self.runs.push(QuadFastRun {
                start: quad_idx,
                end: quad_idx + 1,
                soa_start: soa_idx,
            });
        }
    }

    fn rebuild_from(&mut self, quads: &[Quad]) {
        self.clear();
        let n = quads.len();
        self.bx.reserve(n);
        self.by.reserve(n);
        self.bw.reserve(n);
        self.bh.reserve(n);
        self.payload.reserve(n);
        for (idx, q) in quads.iter().enumerate() {
            self.push_quad(
                idx,
                q.bounds,
                q.content_mask.bounds,
                q.background_fill,
                q.corner_radii,
                q.border_widths,
            );
        }
    }
}

/// Contiguous run of homogeneous glyph sprites eligible for P3 direct-LUT + SIMD batching.
#[derive(Copy, Clone, Debug, PartialEq)]
pub struct GlyphFastRun {
    pub start: usize,
    pub end: usize,
    pub font_id: FontId,
    pub font_size: u32,
    pub color: [f32; 4],
    pub mask: Rect,
    pub glyph_scale: f32,
    pub contrast_gamma: bool,
}

/// Parallel Structure-of-Arrays glyph position/index storage indexed 1:1 with `monochrome_sprites`.
#[derive(Clone, Debug, Default)]
pub struct GlyphSoa {
    pub x: Vec<f32>,
    pub y: Vec<f32>,
    pub glyph_index: Vec<i32>,
    pub runs: Vec<GlyphFastRun>,
}

impl GlyphSoa {
    fn clear(&mut self) {
        self.x.clear();
        self.y.clear();
        self.glyph_index.clear();
        self.runs.clear();
    }

    fn reserve(&mut self, additional: usize) {
        self.x.reserve(additional);
        self.y.reserve(additional);
        self.glyph_index.reserve(additional);
    }

    #[inline]
    fn push_sprite(&mut self, idx: usize, sp: &MonochromeSprite) {
        self.x.push(sp.bounds.x);
        self.y.push(sp.bounds.y);
        if let MonochromeSource::Glyph {
            font_id,
            font_size,
            glyph_index,
            apply_glyph_bearing: true,
        } = sp.source
            && glyph_index >= 0
            && sp.transformation == TransformationMatrix::IDENTITY
            && !sp.subpixel
            && sp.external_texture.is_none()
            && sp.bounds.width <= 0.0
            && sp.bounds.height <= 0.0
        {
            self.glyph_index.push(glyph_index);
            if let Some(last) = self.runs.last_mut()
                && last.end == idx
                && last.font_id == font_id
                && last.font_size == font_size
                && last.color == sp.color
                && last.mask == sp.content_mask.bounds
                && last.glyph_scale.to_bits() == sp.glyph_scale.to_bits()
                && last.contrast_gamma == sp.contrast_gamma
            {
                last.end = idx + 1;
            } else {
                self.runs.push(GlyphFastRun {
                    start: idx,
                    end: idx + 1,
                    font_id,
                    font_size,
                    color: sp.color,
                    mask: sp.content_mask.bounds,
                    glyph_scale: sp.glyph_scale,
                    contrast_gamma: sp.contrast_gamma,
                });
            }
        } else {
            self.glyph_index.push(0);
        }
    }

    fn rebuild_from(&mut self, sprites: &[MonochromeSprite]) {
        self.clear();
        self.reserve(sprites.len());
        for (idx, sp) in sprites.iter().enumerate() {
            self.push_sprite(idx, sp);
        }
    }
}

#[inline]
fn rect_intersect(a: Rect, b: Rect) -> Rect {
    let x0 = a.x.max(b.x);
    let y0 = a.y.max(b.y);
    let x1 = (a.x + a.width).min(b.x + b.width);
    let y1 = (a.y + a.height).min(b.y + b.height);
    Rect::new(x0, y0, (x1 - x0).max(0.0), (y1 - y0).max(0.0))
}

#[inline]
fn rect_is_empty(r: Rect) -> bool {
    !(r.width > 0.0 && r.height > 0.0)
}

#[inline]
fn transform_bounds(xform: TransformationMatrix, bounds: Rect) -> Rect {
    if xform == TransformationMatrix::IDENTITY {
        return bounds;
    }
    let rs = xform.rotation_scale;
    let t = xform.translation;
    let corners = [
        (bounds.x, bounds.y),
        (bounds.x + bounds.width, bounds.y),
        (bounds.x, bounds.y + bounds.height),
        (bounds.x + bounds.width, bounds.y + bounds.height),
    ];
    let mut min_x = f32::INFINITY;
    let mut min_y = f32::INFINITY;
    let mut max_x = f32::NEG_INFINITY;
    let mut max_y = f32::NEG_INFINITY;
    for (cx, cy) in corners {
        let px = rs[0][0] * cx + rs[0][1] * cy + t[0];
        let py = rs[1][0] * cx + rs[1][1] * cy + t[1];
        min_x = min_x.min(px);
        min_y = min_y.min(py);
        max_x = max_x.max(px);
        max_y = max_y.max(py);
    }
    Rect::new(
        min_x,
        min_y,
        (max_x - min_x).max(0.0),
        (max_y - min_y).max(0.0),
    )
}

/// Sorts small `(order, index)` pairs instead of moving large primitives during comparison sort,
/// then applies the resulting permutation in place once. Ties preserve insertion order.
/// Returns `true` when elements were reordered.
fn sort_in_place<T: Copy>(
    primitives: &mut [T],
    keys: &mut Vec<(DrawOrder, u32)>,
    key: impl Fn(&T) -> DrawOrder,
) -> bool {
    if primitives.len() <= 1 || primitives.is_sorted_by_key(&key) {
        return false;
    }
    keys.clear();
    keys.extend(
        primitives
            .iter()
            .enumerate()
            .map(|(index, primitive)| (key(primitive), index as u32)),
    );
    keys.sort_unstable();

    for start in 0..primitives.len() {
        if keys[start].1 as usize == start {
            continue;
        }
        let displaced = primitives[start];
        let mut target = start;
        loop {
            let source = keys[target].1 as usize;
            keys[target].1 = target as u32;
            if source == start {
                primitives[target] = displaced;
                break;
            }
            primitives[target] = primitives[source];
            target = source;
        }
    }
    true
}

/// Zero-allocation O(1)-per-batch streaming iterator over [`PrimitiveBatch`] slices in strict
/// [`DrawOrder`].
pub struct SceneBatchIter<'a> {
    scene: &'a Scene,
    run_idx: usize,
}

impl<'a> Iterator for SceneBatchIter<'a> {
    type Item = PrimitiveBatch<'a>;

    fn next(&mut self) -> Option<Self::Item> {
        let run = *self.scene.runs.get(self.run_idx)?;
        self.run_idx += 1;
        Some(match run.kind {
            PrimitiveKind::Quad => PrimitiveBatch::Quads(&self.scene.quads[run.start..run.end]),
            PrimitiveKind::Shadow => {
                PrimitiveBatch::Shadows(&self.scene.shadows[run.start..run.end])
            }
            PrimitiveKind::Underline => {
                PrimitiveBatch::Underlines(&self.scene.underlines[run.start..run.end])
            }
            PrimitiveKind::MonochromeSprite => PrimitiveBatch::MonochromeSprites(
                &self.scene.monochrome_sprites[run.start..run.end],
            ),
            PrimitiveKind::PolychromeSprite => PrimitiveBatch::PolychromeSprites(
                &self.scene.polychrome_sprites[run.start..run.end],
            ),
            PrimitiveKind::Path => PrimitiveBatch::Paths {
                meshes: &self.scene.paths[run.start..run.end],
                vertices: &self.scene.path_vertices,
            },
            PrimitiveKind::PathTile => PrimitiveBatch::PathTiles {
                tiles: &self.scene.path_tiles[run.start..run.end],
                curves: &self.scene.path_tile_curves,
                paints: &self.scene.path_paints,
            },
        })
    }
}

static NEXT_SCENE_ID: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);

#[inline]
fn next_scene_id() -> u64 {
    NEXT_SCENE_ID.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
}

/// Retained per-frame 2D scene collecting layered primitives for batched GPU submission.
///
/// By default, primitives preserve immediate insertion-order batching so [`Scene::iter_batches`]
/// and [`Scene::batches`] can be read right after insertion without calling [`Scene::finish`].
/// Callers can opt into spatial draw-order coalescing with [`Scene::set_batch_coalescing`]`(true)`
/// and finalize each frame with [`Scene::finish`].
#[derive(Debug)]
pub struct Scene {
    scene_id: u64,
    revision: u64,
    quads: Vec<Quad>,
    quad_soa: QuadSoa,
    shadows: Vec<Shadow>,
    underlines: Vec<Underline>,
    monochrome_sprites: Vec<MonochromeSprite>,
    glyph_soa: GlyphSoa,
    polychrome_sprites: Vec<PolychromeSprite>,
    has_polychrome_glyphs: bool,
    paths: Vec<PathMesh>,
    path_vertices: Vec<PathVertex>,
    path_tiles: Vec<PathTile>,
    path_tile_curves: Vec<PathCurve>,
    path_paints: Vec<PathPaint>,
    runs: Vec<BatchRun>,
    bounds_tree: BoundsTree,
    sort_keys: Vec<(DrawOrder, u32)>,
    mask_stack: Vec<ContentMask>,
    next_linear_order: DrawOrder,
    coalesce_batches: bool,
    finished: bool,
}

impl Default for Scene {
    fn default() -> Self {
        Self {
            scene_id: next_scene_id(),
            revision: 1,
            quads: Vec::new(),
            quad_soa: QuadSoa::default(),
            shadows: Vec::new(),
            underlines: Vec::new(),
            monochrome_sprites: Vec::new(),
            glyph_soa: GlyphSoa::default(),
            polychrome_sprites: Vec::new(),
            has_polychrome_glyphs: false,
            paths: Vec::new(),
            path_vertices: Vec::new(),
            path_tiles: Vec::new(),
            path_tile_curves: Vec::new(),
            path_paints: Vec::new(),
            runs: Vec::new(),
            bounds_tree: BoundsTree::default(),
            sort_keys: Vec::new(),
            mask_stack: Vec::new(),
            next_linear_order: 0,
            coalesce_batches: false,
            finished: false,
        }
    }
}

impl Clone for Scene {
    fn clone(&self) -> Self {
        Self {
            scene_id: next_scene_id(),
            revision: 1,
            quads: self.quads.clone(),
            quad_soa: self.quad_soa.clone(),
            shadows: self.shadows.clone(),
            underlines: self.underlines.clone(),
            monochrome_sprites: self.monochrome_sprites.clone(),
            glyph_soa: self.glyph_soa.clone(),
            polychrome_sprites: self.polychrome_sprites.clone(),
            has_polychrome_glyphs: self.has_polychrome_glyphs,
            paths: self.paths.clone(),
            path_vertices: self.path_vertices.clone(),
            path_tiles: self.path_tiles.clone(),
            path_tile_curves: self.path_tile_curves.clone(),
            path_paints: self.path_paints.clone(),
            runs: self.runs.clone(),
            bounds_tree: self.bounds_tree.clone(),
            sort_keys: self.sort_keys.clone(),
            mask_stack: self.mask_stack.clone(),
            next_linear_order: self.next_linear_order,
            coalesce_batches: self.coalesce_batches,
            finished: self.finished,
        }
    }
}

impl Scene {
    pub fn new() -> Self {
        Self::default()
    }

    #[inline]
    fn bump_revision(&mut self) {
        self.revision = self.revision.wrapping_add(1);
    }

    #[inline]
    pub fn cache_key(&self) -> (u64, u64) {
        (self.scene_id, self.revision)
    }

    /// Controls whether `Scene` assigns minimal non-overlapping [`DrawOrder`] layers via its
    /// spatial [`BoundsTree`] (disabled by default so public callers get immediate insertion-order
    /// batching without calling [`Scene::finish`]). When enabled, callers must invoke
    /// [`Scene::finish`] at their frame boundary before iterating batches.
    pub fn set_batch_coalescing(&mut self, enabled: bool) {
        if self.coalesce_batches != enabled {
            self.coalesce_batches = enabled;
            self.bump_revision();
        }
    }

    pub fn clear(&mut self) {
        self.quads.clear();
        self.quad_soa.clear();
        self.shadows.clear();
        self.underlines.clear();
        self.monochrome_sprites.clear();
        self.glyph_soa.clear();
        self.polychrome_sprites.clear();
        self.has_polychrome_glyphs = false;
        self.paths.clear();
        self.path_vertices.clear();
        self.path_tiles.clear();
        self.path_tile_curves.clear();
        self.path_paints.clear();
        self.runs.clear();
        self.bounds_tree.clear();
        self.mask_stack.clear();
        self.next_linear_order = 1;
        self.finished = false;
        self.bump_revision();
    }

    /// Read-only view of quads in insertion / draw order.
    pub fn quads(&self) -> &[Quad] {
        &self.quads
    }

    #[inline]
    pub fn quad_soa(&self) -> &QuadSoa {
        &self.quad_soa
    }

    #[inline]
    pub fn quad_slice_range(&self, quads: &[Quad]) -> Option<std::ops::Range<usize>> {
        if self.quad_soa.runs.is_empty() || quads.is_empty() {
            return None;
        }
        let base = self.quads.as_ptr() as usize;
        let ptr = quads.as_ptr() as usize;
        let stride = std::mem::size_of::<Quad>();
        if ptr < base || !(ptr - base).is_multiple_of(stride) {
            return None;
        }
        let start = (ptr - base) / stride;
        let end = start.checked_add(quads.len())?;
        (end <= self.quads.len()).then_some(start..end)
    }

    #[inline]
    pub fn glyph_soa(&self) -> &GlyphSoa {
        &self.glyph_soa
    }

    #[inline]
    pub fn monochrome_slice_range(
        &self,
        sprites: &[MonochromeSprite],
    ) -> Option<std::ops::Range<usize>> {
        if self.glyph_soa.runs.is_empty()
            || self.glyph_soa.x.len() != self.monochrome_sprites.len()
            || sprites.is_empty()
        {
            return None;
        }
        let base = self.monochrome_sprites.as_ptr() as usize;
        let ptr = sprites.as_ptr() as usize;
        let stride = std::mem::size_of::<MonochromeSprite>();
        if ptr < base || !(ptr - base).is_multiple_of(stride) {
            return None;
        }
        let start = (ptr - base) / stride;
        let end = start.checked_add(sprites.len())?;
        (end <= self.monochrome_sprites.len()).then_some(start..end)
    }

    /// Read-only view of shadows in insertion / draw order.
    pub fn shadows(&self) -> &[Shadow] {
        &self.shadows
    }

    /// Read-only view of underlines in insertion / draw order.
    pub fn underlines(&self) -> &[Underline] {
        &self.underlines
    }

    /// Read-only view of monochrome sprites in insertion / draw order.
    pub fn monochrome_sprites(&self) -> &[MonochromeSprite] {
        &self.monochrome_sprites
    }

    /// Read-only view of polychrome sprites in insertion / draw order.
    pub fn polychrome_sprites(&self) -> &[PolychromeSprite] {
        &self.polychrome_sprites
    }

    #[inline]
    pub fn has_glyph_sprites(&self) -> bool {
        !self.monochrome_sprites.is_empty() || self.has_polychrome_glyphs
    }

    /// Read-only view of tessellated vector path meshes in insertion / draw order.
    pub fn paths(&self) -> &[PathMesh] {
        &self.paths
    }

    /// Read-only view of all tessellated vector path triangle vertices in this scene.
    pub fn path_vertices(&self) -> &[PathVertex] {
        &self.path_vertices
    }

    /// Read-only view of GPU Slug path tiles in insertion / draw order.
    pub fn path_tiles(&self) -> &[PathTile] {
        &self.path_tiles
    }

    /// Read-only view of GPU Slug quadratic Bézier curves referenced by [`Self::path_tiles`].
    pub fn path_curves(&self) -> &[PathCurve] {
        &self.path_tile_curves
    }

    pub fn is_empty(&self) -> bool {
        self.quads.is_empty()
            && self.shadows.is_empty()
            && self.underlines.is_empty()
            && self.monochrome_sprites.is_empty()
            && self.polychrome_sprites.is_empty()
            && self.paths.is_empty()
            && self.path_tiles.is_empty()
    }

    pub fn primitive_count(&self) -> usize {
        self.quads.len()
            + self.shadows.len()
            + self.underlines.len()
            + self.monochrome_sprites.len()
            + self.polychrome_sprites.len()
            + self.paths.len()
            + self.path_tiles.len()
    }

    #[inline]
    fn record_linear_run(&mut self, kind: PrimitiveKind, start: usize, end: usize) {
        if let Some(last) = self.runs.last_mut()
            && last.kind == kind
            && last.end == start
        {
            last.end = end;
        } else {
            self.runs.push(BatchRun { kind, start, end });
        }
    }

    #[inline]
    fn alloc_order_for(&mut self, clipped_bounds: Rect, kind: PrimitiveKind) -> DrawOrder {
        self.bump_revision();
        if !self.coalesce_batches {
            let order = self.next_linear_order;
            self.next_linear_order = self.next_linear_order.saturating_add(1);
            order
        } else {
            self.finished = false;
            self.bounds_tree.insert(clipped_bounds, kind, kind)
        }
    }

    /// Returns the active [`ContentMask`] at the top of the clip stack (or unbounded if empty).
    pub fn current_content_mask(&self) -> ContentMask {
        self.mask_stack.last().copied().unwrap_or_default()
    }

    /// Pushes a clip rect intersected with the currently active [`ContentMask`].
    pub fn push_content_mask(&mut self, bounds: Rect) -> ContentMask {
        let intersected = self
            .current_content_mask()
            .intersect(ContentMask::new(bounds));
        self.mask_stack.push(intersected);
        intersected
    }

    /// Pushes the bottom (root) mask of the clip stack, ignoring every nested clip, until the
    /// matching [`Self::pop_content_mask`].
    pub fn push_root_content_mask(&mut self) -> ContentMask {
        let root = self.mask_stack.first().copied().unwrap_or_default();
        self.mask_stack.push(root);
        root
    }

    /// Pops the top clip mask from the stack.
    pub fn pop_content_mask(&mut self) {
        self.mask_stack.pop();
    }

    /// Replaces the top-level content mask directly (clearing any nested clip stack).
    /// Useful when translating an upstream scene whose primitives already carry their final clip.
    #[inline]
    pub fn set_content_mask(&mut self, mask: ContentMask) {
        self.mask_stack.clear();
        self.mask_stack.push(mask);
    }

    /// Runs `f` with `bounds` intersected onto the active clip stack.
    pub fn with_content_mask<R>(&mut self, bounds: Rect, f: impl FnOnce(&mut Self) -> R) -> R {
        self.push_content_mask(bounds);
        let result = f(self);
        self.pop_content_mask();
        result
    }

    pub fn insert_quad(
        &mut self,
        bounds: Rect,
        background: [f32; 4],
        border_color: [f32; 4],
        corner_radii: Corners,
        border_widths: Edges,
    ) {
        self.insert_quad_ex(
            bounds,
            QuadBackground::Solid(background),
            border_color,
            corner_radii,
            border_widths,
            BorderStyle::Solid,
        );
    }

    /// Inserts a quad with full background fill (solid, linear gradient, pattern) and border style.
    pub fn insert_quad_ex(
        &mut self,
        bounds: Rect,
        background_fill: QuadBackground,
        border_color: [f32; 4],
        corner_radii: Corners,
        border_widths: Edges,
        border_style: BorderStyle,
    ) {
        let content_mask = self.current_content_mask();
        let clipped = rect_intersect(bounds, content_mask.bounds);
        if rect_is_empty(clipped) {
            return;
        }
        let order = self.alloc_order_for(clipped, PrimitiveKind::Quad);
        let idx = self.quads.len();
        self.quads.push(Quad {
            order,
            bounds,
            content_mask,
            background: background_fill.primary_color(),
            background_fill,
            border_color,
            corner_radii,
            border_widths,
            border_style,
        });
        self.quad_soa.push_quad(
            idx,
            bounds,
            content_mask.bounds,
            background_fill,
            corner_radii,
            border_widths,
        );
        if !self.coalesce_batches {
            self.record_linear_run(PrimitiveKind::Quad, idx, idx + 1);
        }
    }

    /// Inserts a batch of mutually disjoint, axis-aligned solid-color quads (no borders or
    /// corner radii), such as a regular background dot grid, using a single `BoundsTree`
    /// insertion over their clipped union rectangle instead of one R-tree insertion per quad.
    pub fn insert_disjoint_solid_quads(&mut self, rects: &[Rect], color: [f32; 4]) {
        if rects.is_empty() || color[3] <= 0.0 {
            return;
        }
        let content_mask = self.current_content_mask();
        let mask = content_mask.bounds;
        let mut min_x = f32::INFINITY;
        let mut min_y = f32::INFINITY;
        let mut max_x = f32::NEG_INFINITY;
        let mut max_y = f32::NEG_INFINITY;
        let mut visible_count = 0usize;
        for &b in rects {
            let c = rect_intersect(b, mask);
            if rect_is_empty(c) {
                continue;
            }
            min_x = min_x.min(c.x);
            min_y = min_y.min(c.y);
            max_x = max_x.max(c.x + c.width);
            max_y = max_y.max(c.y + c.height);
            visible_count += 1;
        }
        if visible_count == 0 {
            return;
        }
        let union_rect = Rect::new(min_x, min_y, max_x - min_x, max_y - min_y);
        let order = self.alloc_order_for(union_rect, PrimitiveKind::Quad);
        let start_idx = self.quads.len();
        self.quads.reserve(visible_count);
        let fill = QuadBackground::Solid(color);
        for &bounds in rects {
            let c = rect_intersect(bounds, mask);
            if rect_is_empty(c) {
                continue;
            }
            let idx = self.quads.len();
            self.quads.push(Quad {
                order,
                bounds,
                content_mask,
                background: color,
                background_fill: fill,
                border_color: [0.0; 4],
                corner_radii: Corners::ZERO,
                border_widths: Edges::ZERO,
                border_style: BorderStyle::Solid,
            });
            self.quad_soa.push_quad(
                idx,
                bounds,
                mask,
                fill,
                Corners::ZERO,
                Edges::ZERO,
            );
        }
        let end_idx = self.quads.len();
        if !self.coalesce_batches && end_idx > start_idx {
            self.record_linear_run(PrimitiveKind::Quad, start_idx, end_idx);
        }
    }

    /// Inserts a drop shadow cast by `bounds` with `corner_radii` and Gaussian blur `blur_radius`.
    pub fn insert_shadow(
        &mut self,
        bounds: Rect,
        corner_radii: Corners,
        color: [f32; 4],
        blur_radius: f32,
    ) {
        let blur = blur_radius.max(0.0);
        let pad = (blur * 3.0).max(2.0);
        let paint_bounds = Rect::new(
            bounds.x - pad,
            bounds.y - pad,
            bounds.width + pad * 2.0,
            bounds.height + pad * 2.0,
        );
        self.insert_shadow_ex(
            paint_bounds,
            corner_radii,
            bounds,
            corner_radii,
            color,
            blur,
            false,
        );
    }

    /// Inserts an analytical 2D blurred rounded-rectangle drop or inset shadow.
    #[allow(clippy::too_many_arguments)]
    pub fn insert_shadow_ex(
        &mut self,
        bounds: Rect,
        corner_radii: Corners,
        shape_bounds: Rect,
        shape_corner_radii: Corners,
        color: [f32; 4],
        blur_radius: f32,
        inset: bool,
    ) {
        let content_mask = self.current_content_mask();
        let clipped = rect_intersect(bounds, content_mask.bounds);
        if rect_is_empty(clipped) {
            return;
        }
        let order = self.alloc_order_for(clipped, PrimitiveKind::Shadow);
        let idx = self.shadows.len();
        self.shadows.push(Shadow {
            order,
            bounds,
            content_mask,
            corner_radii,
            shape_bounds,
            shape_corner_radii,
            color,
            blur_radius: blur_radius.max(0.0),
            inset,
        });
        if !self.coalesce_batches {
            self.record_linear_run(PrimitiveKind::Shadow, idx, idx + 1);
        }
    }

    pub fn insert_underline(&mut self, bounds: Rect, color: [f32; 4], thickness: f32, wavy: bool) {
        let content_mask = self.current_content_mask();
        let clipped = rect_intersect(bounds, content_mask.bounds);
        if rect_is_empty(clipped) {
            return;
        }
        let order = self.alloc_order_for(clipped, PrimitiveKind::Underline);
        let idx = self.underlines.len();
        self.underlines.push(Underline {
            order,
            bounds,
            content_mask,
            color,
            thickness: thickness.max(1.0),
            wavy,
        });
        if !self.coalesce_batches {
            self.record_linear_run(PrimitiveKind::Underline, idx, idx + 1);
        }
    }

    pub fn insert_monochrome_sprite(
        &mut self,
        bounds: Rect,
        source: MonochromeSource,
        color: [f32; 4],
    ) {
        let contrast_gamma = matches!(source, MonochromeSource::Glyph { .. });
        self.insert_monochrome_sprite_ex(
            bounds,
            source,
            color,
            1.0,
            TransformationMatrix::IDENTITY,
            contrast_gamma,
            false,
            None,
        );
    }

    /// Inserts a monochrome or subpixel sprite with physical glyph scale, 2D affine transform,
    /// contrast/gamma control, and optional external texture binding.
    #[allow(clippy::too_many_arguments)]
    pub fn insert_monochrome_sprite_ex(
        &mut self,
        bounds: Rect,
        source: MonochromeSource,
        color: [f32; 4],
        glyph_scale: f32,
        transformation: TransformationMatrix,
        contrast_gamma: bool,
        subpixel: bool,
        external_texture: Option<ImageId>,
    ) {
        let scale = if glyph_scale.is_finite() && glyph_scale > 0.0 {
            glyph_scale
        } else {
            1.0
        };
        let content_mask = self.current_content_mask();
        let has_unresolved_glyph_bounds = matches!(
            source,
            MonochromeSource::Glyph {
                apply_glyph_bearing: true,
                ..
            }
        ) && (bounds.width <= 0.0 || bounds.height <= 0.0);
        let clipped = if has_unresolved_glyph_bounds {
            // Exact bitmap bearings and dimensions are not known until the renderer resolves
            // this glyph; never cull by guessed em-box bounds, and use the active clip mask as
            // a conservative ordering barrier in `BoundsTree`.
            content_mask.bounds
        } else {
            rect_intersect(
                transform_bounds(transformation, bounds),
                content_mask.bounds,
            )
        };
        if rect_is_empty(clipped) {
            return;
        }
        let order = self.alloc_order_for(clipped, PrimitiveKind::MonochromeSprite);
        let idx = self.monochrome_sprites.len();
        let sprite = MonochromeSprite {
            order,
            bounds,
            content_mask,
            source,
            color,
            glyph_scale: scale,
            transformation,
            contrast_gamma,
            subpixel,
            external_texture,
        };
        self.monochrome_sprites.push(sprite);
        self.glyph_soa.push_sprite(idx, &sprite);
        if !self.coalesce_batches {
            self.record_linear_run(PrimitiveKind::MonochromeSprite, idx, idx + 1);
        }
    }

    pub fn insert_polychrome_sprite(
        &mut self,
        bounds: Rect,
        source: PolychromeSource,
        corner_radii: Corners,
        opacity: f32,
        grayscale: bool,
    ) {
        self.insert_polychrome_sprite_ex(bounds, source, corner_radii, opacity, grayscale, None);
    }

    /// Inserts a polychrome RGBA sprite with optional sub-rectangle UV bounds inside an `ImageId`.
    pub fn insert_polychrome_sprite_ex(
        &mut self,
        bounds: Rect,
        source: PolychromeSource,
        corner_radii: Corners,
        opacity: f32,
        grayscale: bool,
        uv_bounds: Option<AtlasTile>,
    ) {
        let content_mask = self.current_content_mask();
        let has_unresolved_glyph_bounds = matches!(
            source,
            PolychromeSource::Glyph {
                apply_glyph_bearing: true,
                ..
            }
        ) && (bounds.width <= 0.0 || bounds.height <= 0.0);
        let clipped = if has_unresolved_glyph_bounds {
            content_mask.bounds
        } else {
            rect_intersect(bounds, content_mask.bounds)
        };
        if rect_is_empty(clipped) {
            return;
        }
        let order = self.alloc_order_for(clipped, PrimitiveKind::PolychromeSprite);
        let idx = self.polychrome_sprites.len();
        if matches!(source, PolychromeSource::Glyph { .. }) {
            self.has_polychrome_glyphs = true;
        }
        self.polychrome_sprites.push(PolychromeSprite {
            order,
            bounds,
            content_mask,
            source,
            corner_radii,
            opacity: opacity.clamp(0.0, 1.0),
            grayscale,
            uv_bounds,
        });
        if !self.coalesce_batches {
            self.record_linear_run(PrimitiveKind::PolychromeSprite, idx, idx + 1);
        }
    }

    /// Appends a pre-tessellated solid-color triangle list (`vertices.len()` must be a multiple
    /// of 3; trailing partial vertices are ignored) under the active [`ContentMask`].
    pub fn insert_path_triangles(&mut self, vertices: &[PathVertex], color: [f32; 4]) {
        let usable = (vertices.len() / 3) * 3;
        if usable == 0 || color[3] <= 0.0001 {
            return;
        }
        let content_mask = self.current_content_mask();
        let mut min_x = f32::INFINITY;
        let mut min_y = f32::INFINITY;
        let mut max_x = f32::NEG_INFINITY;
        let mut max_y = f32::NEG_INFINITY;
        for v in &vertices[..usable] {
            min_x = min_x.min(v.x);
            min_y = min_y.min(v.y);
            max_x = max_x.max(v.x);
            max_y = max_y.max(v.y);
        }
        let raw_bounds = Rect::new(min_x, min_y, max_x - min_x, max_y - min_y);
        let clipped = rect_intersect(raw_bounds, content_mask.bounds);
        if rect_is_empty(clipped) {
            return;
        }
        let order = self.alloc_order_for(clipped, PrimitiveKind::Path);
        let vertex_start = self.path_vertices.len();
        self.path_vertices.extend_from_slice(&vertices[..usable]);
        let vertex_end = self.path_vertices.len();
        let idx = self.paths.len();
        self.paths.push(PathMesh {
            order,
            content_mask,
            color,
            vertex_start,
            vertex_end,
        });
        if !self.coalesce_batches {
            self.record_linear_run(PrimitiveKind::Path, idx, idx + 1);
        }
    }

    /// Inserts a GPU Slug curve-tiled vector path in physical pixel coordinates.
    pub fn insert_path_tiles(
        &mut self,
        bounds_phys: Rect,
        content_mask_phys: Rect,
        background: QuadBackground,
        even_odd: bool,
        curves: &[PathCurve],
        tiles: &[PathTile],
    ) {
        if tiles.is_empty() {
            return;
        }
        let clipped_phys = rect_intersect(bounds_phys, content_mask_phys);
        if rect_is_empty(clipped_phys) {
            return;
        }
        // PathTile coordinates are in physical device pixels while other primitives are in logical
        // pixels. Expand conservatively across common display scales [0.5, 4.0] so overlaps with
        // logical-pixel primitives are never missed regardless of window scale_factor.
        let x0 = clipped_phys.x;
        let y0 = clipped_phys.y;
        let x1 = x0 + clipped_phys.width;
        let y1 = y0 + clipped_phys.height;
        let lx0 = x0.min(x0 * 0.25).min(x0 * 2.0);
        let ly0 = y0.min(y0 * 0.25).min(y0 * 2.0);
        let lx1 = x1.max(x1 * 0.25).max(x1 * 2.0);
        let ly1 = y1.max(y1 * 0.25).max(y1 * 2.0);
        let logical_bounds = Rect::new(lx0, ly0, (lx1 - lx0).max(0.0), (ly1 - ly0).max(0.0));
        let order = self.alloc_order_for(logical_bounds, PrimitiveKind::PathTile);
        let paint_index = self.path_paints.len();
        self.path_paints.push(PathPaint {
            order,
            bounds: bounds_phys,
            content_mask: content_mask_phys,
            background,
            even_odd,
        });
        let curve_base = self.path_tile_curves.len();
        self.path_tile_curves.extend_from_slice(curves);
        let tile_start = self.path_tiles.len();
        self.path_tiles.reserve(tiles.len());
        for &tile in tiles {
            self.path_tiles.push(PathTile {
                paint_index,
                curve_start: curve_base + tile.curve_start,
                ..tile
            });
        }
        if !self.coalesce_batches {
            self.record_linear_run(PrimitiveKind::PathTile, tile_start, self.path_tiles.len());
        }
    }

    /// Inserts a run of shaped glyphs at `(origin_x, baseline_y)` under the active clip mask.
    ///
    /// Monochrome (`A8`) glyphs are tinted by `color`; color (`RGBA8`, e.g. emoji) glyphs are
    /// automatically resolved at the renderer's glyph cache and drawn in full color with
    /// `color[3]` opacity in the same atlas batch.
    pub fn insert_shaped_glyphs(
        &mut self,
        glyphs: &[ShapedGlyph],
        origin_x: f32,
        baseline_y: f32,
        color: [f32; 4],
    ) {
        self.insert_shaped_glyphs_scaled(glyphs, origin_x, baseline_y, color, 1.0);
    }

    /// Inserts a run of shaped glyphs rasterized at `glyph_scale` physical pixel scale
    /// (e.g., `window.scale_factor()`), placing them in logical window coordinates so HiDPI
    /// text is rasterized crisply at native display resolution.
    pub fn insert_shaped_glyphs_scaled(
        &mut self,
        glyphs: &[ShapedGlyph],
        origin_x: f32,
        baseline_y: f32,
        color: [f32; 4],
        glyph_scale: f32,
    ) {
        let scale = if glyph_scale.is_finite() && glyph_scale > 0.0 {
            glyph_scale
        } else {
            1.0
        };
        let inv_scale = 1.0 / scale;
        let content_mask = self.current_content_mask();
        if rect_is_empty(content_mask.bounds) {
            return;
        }

        let mut drawable_count = 0usize;
        for g in glyphs {
            let repeat = g.repeat.max(1);
            if g.glyph_index != 0 && g.font_id.raw() != 0 && g.font_size > 0 {
                drawable_count += usize::from(repeat);
            }
        }
        if drawable_count == 0 {
            return;
        }

        // Exact bitmap bearings and dimensions are not known until the renderer resolves
        // each glyph; never discard a run using guessed em-box bounds, and preserve painter
        // order across other primitive kinds within `content_mask` via a conservative barrier.
        let order = self.alloc_order_for(content_mask.bounds, PrimitiveKind::MonochromeSprite);
        let start_idx = self.monochrome_sprites.len();
        self.monochrome_sprites.reserve(drawable_count);
        self.glyph_soa.reserve(drawable_count);
        let mut pen_x = origin_x;
        for g in glyphs {
            let repeat = g.repeat.max(1);
            let adv = g.advance * inv_scale;
            let drawable = g.glyph_index != 0 && g.font_id.raw() != 0 && g.font_size > 0;
            for _ in 0..repeat {
                if drawable {
                    let sprite_idx = self.monochrome_sprites.len();
                    let sprite = MonochromeSprite {
                        order,
                        bounds: Rect::new(
                            pen_x + g.x_off * inv_scale,
                            baseline_y + g.y_off * inv_scale,
                            0.0,
                            0.0,
                        ),
                        content_mask,
                        source: MonochromeSource::Glyph {
                            font_id: g.font_id,
                            font_size: g.font_size as u32,
                            glyph_index: g.glyph_index,
                            apply_glyph_bearing: true,
                        },
                        color,
                        glyph_scale: scale,
                        transformation: TransformationMatrix::IDENTITY,
                        contrast_gamma: true,
                        subpixel: false,
                        external_texture: None,
                    };
                    self.monochrome_sprites.push(sprite);
                    self.glyph_soa.push_sprite(sprite_idx, &sprite);
                }
                pen_x += adv;
            }
        }
        if !self.coalesce_batches {
            self.record_linear_run(
                PrimitiveKind::MonochromeSprite,
                start_idx,
                self.monochrome_sprites.len(),
            );
        }
    }

    /// Finalizes the scene for submission when spatial batch coalescing is enabled, sorting each
    /// primitive kind stably by its [`BoundsTree`]-assigned [`DrawOrder`] and building contiguous
    /// `(order, kind)` batch runs. No-op when spatial coalescing is disabled.
    pub fn finish(&mut self) {
        if self.finished {
            return;
        }
        self.bump_revision();
        if !self.coalesce_batches {
            self.finished = true;
            return;
        }
        sort_in_place(&mut self.shadows, &mut self.sort_keys, |p| p.order);
        if sort_in_place(&mut self.quads, &mut self.sort_keys, |p| p.order)
            && !self.quad_soa.runs.is_empty()
        {
            self.quad_soa.rebuild_from(&self.quads);
        }
        sort_in_place(&mut self.paths, &mut self.sort_keys, |p| p.order);
        {
            let paints = &self.path_paints;
            sort_in_place(&mut self.path_tiles, &mut self.sort_keys, |t| {
                paints[t.paint_index].order
            });
        }
        sort_in_place(&mut self.underlines, &mut self.sort_keys, |p| p.order);
        if sort_in_place(&mut self.monochrome_sprites, &mut self.sort_keys, |p| {
            p.order
        }) {
            self.glyph_soa.rebuild_from(&self.monochrome_sprites);
        }
        sort_in_place(&mut self.polychrome_sprites, &mut self.sort_keys, |p| {
            p.order
        });

        self.build_runs();
        self.finished = true;
    }

    fn build_runs(&mut self) {
        self.runs.clear();
        let mut i_shadow = 0usize;
        let mut i_quad = 0usize;
        let mut i_path = 0usize;
        let mut i_tile = 0usize;
        let mut i_ul = 0usize;
        let mut i_mono = 0usize;
        let mut i_poly = 0usize;

        loop {
            let mut heads = [
                (
                    self.shadows.get(i_shadow).map_or(u32::MAX, |p| p.order),
                    PrimitiveKind::Shadow,
                ),
                (
                    self.quads.get(i_quad).map_or(u32::MAX, |p| p.order),
                    PrimitiveKind::Quad,
                ),
                (
                    self.paths.get(i_path).map_or(u32::MAX, |p| p.order),
                    PrimitiveKind::Path,
                ),
                (
                    self.path_tiles
                        .get(i_tile)
                        .map_or(u32::MAX, |t| self.path_paints[t.paint_index].order),
                    PrimitiveKind::PathTile,
                ),
                (
                    self.underlines.get(i_ul).map_or(u32::MAX, |p| p.order),
                    PrimitiveKind::Underline,
                ),
                (
                    self.monochrome_sprites
                        .get(i_mono)
                        .map_or(u32::MAX, |p| p.order),
                    PrimitiveKind::MonochromeSprite,
                ),
                (
                    self.polychrome_sprites
                        .get(i_poly)
                        .map_or(u32::MAX, |p| p.order),
                    PrimitiveKind::PolychromeSprite,
                ),
            ];

            // Find smallest and second-smallest `(order, kind)` without sorting all 7 elements.
            let mut first_idx = 0usize;
            for k in 1..heads.len() {
                if heads[k] < heads[first_idx] {
                    first_idx = k;
                }
            }
            let first = heads[first_idx];
            if first.0 == u32::MAX {
                break;
            }
            heads[first_idx].0 = u32::MAX;
            let mut second = (u32::MAX, PrimitiveKind::PolychromeSprite);
            for &h in &heads {
                if h < second {
                    second = h;
                }
            }

            let kind = first.1;
            let limit = second;
            let (start, end) = match kind {
                PrimitiveKind::Shadow => {
                    let s = i_shadow;
                    let mut e = s + 1;
                    if limit.0 == u32::MAX {
                        e = self.shadows.len();
                    } else {
                        while e < self.shadows.len() && (self.shadows[e].order, kind) < limit {
                            e += 1;
                        }
                    }
                    i_shadow = e;
                    (s, e)
                }
                PrimitiveKind::Quad => {
                    let s = i_quad;
                    let mut e = s + 1;
                    if limit.0 == u32::MAX {
                        e = self.quads.len();
                    } else {
                        while e < self.quads.len() && (self.quads[e].order, kind) < limit {
                            e += 1;
                        }
                    }
                    i_quad = e;
                    (s, e)
                }
                PrimitiveKind::Path => {
                    let s = i_path;
                    let mut e = s + 1;
                    if limit.0 == u32::MAX {
                        e = self.paths.len();
                    } else {
                        while e < self.paths.len() && (self.paths[e].order, kind) < limit {
                            e += 1;
                        }
                    }
                    i_path = e;
                    (s, e)
                }
                PrimitiveKind::PathTile => {
                    let s = i_tile;
                    let mut e = s + 1;
                    if limit.0 == u32::MAX {
                        e = self.path_tiles.len();
                    } else {
                        while e < self.path_tiles.len()
                            && (self.path_paints[self.path_tiles[e].paint_index].order, kind)
                                < limit
                        {
                            e += 1;
                        }
                    }
                    i_tile = e;
                    (s, e)
                }
                PrimitiveKind::Underline => {
                    let s = i_ul;
                    let mut e = s + 1;
                    if limit.0 == u32::MAX {
                        e = self.underlines.len();
                    } else {
                        while e < self.underlines.len() && (self.underlines[e].order, kind) < limit
                        {
                            e += 1;
                        }
                    }
                    i_ul = e;
                    (s, e)
                }
                PrimitiveKind::MonochromeSprite => {
                    let s = i_mono;
                    let mut e = s + 1;
                    if limit.0 == u32::MAX {
                        e = self.monochrome_sprites.len();
                    } else {
                        while e < self.monochrome_sprites.len()
                            && (self.monochrome_sprites[e].order, kind) < limit
                        {
                            e += 1;
                        }
                    }
                    i_mono = e;
                    (s, e)
                }
                PrimitiveKind::PolychromeSprite => {
                    let s = i_poly;
                    let mut e = s + 1;
                    if limit.0 == u32::MAX {
                        e = self.polychrome_sprites.len();
                    } else {
                        while e < self.polychrome_sprites.len()
                            && (self.polychrome_sprites[e].order, kind) < limit
                        {
                            e += 1;
                        }
                    }
                    i_poly = e;
                    (s, e)
                }
            };
            self.runs.push(BatchRun { kind, start, end });
        }
    }

    /// Streams contiguous same-kind [`PrimitiveBatch`] slices in strict [`DrawOrder`]
    /// in O(1) per batch without allocating or scanning.
    pub fn iter_batches(&self) -> SceneBatchIter<'_> {
        debug_assert!(
            !self.coalesce_batches || self.finished || self.is_empty(),
            "Scene::finish() must be called before iterating batches when spatial coalescing is enabled"
        );
        SceneBatchIter {
            scene: self,
            run_idx: 0,
        }
    }

    /// Collects ordered batches grouping coalesced same-kind primitives in `(DrawOrder, kind)`
    /// order.
    pub fn batches(&self) -> Vec<PrimitiveBatch<'_>> {
        self.iter_batches().collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn content_mask_intersection_clamps_nested_clips() {
        let a = ContentMask::new(Rect::new(10.0, 20.0, 100.0, 80.0));
        let b = ContentMask::new(Rect::new(50.0, 10.0, 100.0, 50.0));
        let c = a.intersect(b);
        assert_eq!(c.bounds, Rect::new(50.0, 20.0, 60.0, 40.0));

        let disjoint = a.intersect(ContentMask::new(Rect::new(200.0, 200.0, 10.0, 10.0)));
        assert_eq!(disjoint.bounds.width, 0.0);
        assert_eq!(disjoint.bounds.height, 0.0);
    }

    #[test]
    fn default_scene_iterates_immediately_without_finish() {
        let mut scene = Scene::new();
        scene.insert_quad(
            Rect::new(0.0, 0.0, 40.0, 40.0),
            [1.0; 4],
            [0.0; 4],
            Corners::ZERO,
            Edges::ZERO,
        );
        scene.insert_underline(Rect::new(0.0, 10.0, 20.0, 2.0), [1.0; 4], 2.0, false);
        let batches = scene.batches();
        assert_eq!(batches.len(), 2);
        assert!(matches!(batches[0], PrimitiveBatch::Quads(q) if q.len() == 1));
        assert!(matches!(batches[1], PrimitiveBatch::Underlines(u) if u.len() == 1));
    }

    #[test]
    fn scene_batches_coalesce_non_overlapping_and_preserve_overlapping_z_order() {
        let mut scene = Scene::new();
        scene.set_batch_coalescing(true);
        scene.insert_shadow(
            Rect::new(10.0, 10.0, 100.0, 60.0),
            Corners::all(8.0),
            [0.0, 0.0, 0.0, 0.4],
            12.0,
        );
        scene.insert_quad(
            Rect::new(10.0, 10.0, 100.0, 60.0),
            [1.0; 4],
            [0.0; 4],
            Corners::all(8.0),
            Edges::ZERO,
        );
        scene.insert_quad(
            Rect::new(20.0, 20.0, 80.0, 40.0),
            [0.5; 4],
            [0.0; 4],
            Corners::all(4.0),
            Edges::all(1.0),
        );
        scene.with_content_mask(Rect::new(20.0, 20.0, 80.0, 40.0), |s| {
            s.insert_underline(
                Rect::new(24.0, 45.0, 50.0, 4.0),
                [1.0, 0.2, 0.2, 1.0],
                2.0,
                true,
            );
            s.insert_polychrome_sprite(
                Rect::new(30.0, 24.0, 16.0, 16.0),
                PolychromeSource::Image(ImageId(1)),
                Corners::all(4.0),
                1.0,
                false,
            );
        });
        // Non-overlapping with underline/sprite -> coalesces into order 1 Quads.
        scene.insert_quad(
            Rect::new(0.0, 0.0, 200.0, 24.0),
            [0.1; 4],
            [0.0; 4],
            Corners::ZERO,
            Edges::ZERO,
        );
        // Overlaps polychrome sprite -> must bump to order 2 Quads after sprite.
        scene.insert_quad(
            Rect::new(28.0, 22.0, 24.0, 24.0),
            [0.9; 4],
            [0.0; 4],
            Corners::ZERO,
            Edges::ZERO,
        );
        scene.finish();

        let batches = scene.batches();
        assert_eq!(batches.len(), 5);
        assert!(matches!(batches[0], PrimitiveBatch::Shadows(s) if s.len() == 1));
        assert!(matches!(batches[1], PrimitiveBatch::Quads(q) if q.len() == 3));
        assert!(matches!(batches[2], PrimitiveBatch::Underlines(u) if u.len() == 1 && u[0].wavy));
        assert!(matches!(batches[3], PrimitiveBatch::PolychromeSprites(p) if p.len() == 1));
        assert!(matches!(batches[4], PrimitiveBatch::Quads(q) if q.len() == 1));
        assert_eq!(
            scene.underlines[0].content_mask.bounds,
            Rect::new(20.0, 20.0, 80.0, 40.0)
        );
    }
}
