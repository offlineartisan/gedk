//! Crisp vector SVG element (`Svg`, `svg()`) supporting inline SVG XML or [`crate::AssetSource`]
//! paths, `viewBox` fitting, `TransformationMatrix` transforms, and analytically anti-aliased
//! rendering at arbitrary HiDPI scale factors.

use std::borrow::Cow;
use std::collections::{HashMap, VecDeque};
use std::hash::{DefaultHasher, Hash, Hasher};

use gedk_platform::{PathVertex, TransformationMatrix};

use crate::app::App;
use crate::color::Rgba;
use crate::element::{Element, ElementId, GlobalElementId};
use crate::geometry::{Bounds, Pixels, Point, point, px};
use crate::layout::LayoutId;
use crate::path::{
    FillOptions, FillRule, LineCap, LineJoin, PathBuilder, PathStyle, PathTransform, StrokeOptions,
};
use crate::style::{SharedString, Style, StyleRefinement, Styled};
use crate::window::Window;

const SVG_MESH_CACHE_CAPACITY: usize = 256;

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
struct SvgCacheKey {
    bytes_hash: u64,
    bytes_len: usize,
    width_bits: u32,
    height_bits: u32,
    rs_bits: [u32; 4],
}

struct SvgCacheEntry {
    source_bytes: Vec<u8>,
    verts: Vec<PathVertex>,
}

/// Bounded `App`-owned cache of origin-relative tessellated SVG meshes keyed by
/// exact SVG byte content + size + rotation/scale matrix.
#[derive(Default)]
pub(crate) struct SvgMeshCache {
    entries: HashMap<SvgCacheKey, SvgCacheEntry>,
    order: VecDeque<SvgCacheKey>,
    translated_scratch: Vec<PathVertex>,
}

impl SvgMeshCache {
    pub(crate) fn clear(&mut self) {
        self.entries.clear();
        self.order.clear();
    }

    fn insert(&mut self, key: SvgCacheKey, source_bytes: Vec<u8>, verts: Vec<PathVertex>) {
        if self
            .entries
            .insert(
                key,
                SvgCacheEntry {
                    source_bytes,
                    verts,
                },
            )
            .is_none()
        {
            self.order.push_back(key);
            while self.order.len() > SVG_MESH_CACHE_CAPACITY {
                if let Some(evict) = self.order.pop_front() {
                    self.entries.remove(&evict);
                }
            }
        }
    }
}

#[inline]
fn hash_bytes(bytes: &[u8]) -> u64 {
    let mut h = DefaultHasher::new();
    bytes.hash(&mut h);
    h.finish()
}

fn paint_cached_svg_vertices(
    verts: &[PathVertex],
    dx: f32,
    dy: f32,
    tint: Rgba,
    scratch: &mut Vec<PathVertex>,
    window: &mut Window,
) {
    if verts.is_empty() || tint.a <= 0.0001 {
        return;
    }
    scratch.clear();
    scratch.reserve(verts.len());
    for v in verts {
        scratch.push(PathVertex {
            x: v.x + dx,
            y: v.y + dy,
            aa_u: v.aa_u,
            aa_v: v.aa_v,
            aa_half_width: v.aa_half_width,
        });
    }
    window
        .scene_mut()
        .insert_path_triangles(scratch, tint.to_array());
}

/// Constructs a new vector [`Svg`] element.
pub fn svg() -> Svg {
    Svg {
        path: None,
        inline_svg: None,
        style: StyleRefinement::default(),
        color: None,
        transformation: TransformationMatrix::IDENTITY,
    }
}

/// Vector SVG icon element rendered with analytical anti-aliasing at full display resolution.
pub struct Svg {
    path: Option<SharedString>,
    inline_svg: Option<SharedString>,
    style: StyleRefinement,
    color: Option<Rgba>,
    transformation: TransformationMatrix,
}

impl Svg {
    /// Sets the asset path to load from [`App::asset_source`].
    pub fn path(mut self, path: impl Into<SharedString>) -> Self {
        self.path = Some(path.into());
        self
    }

    /// Supplies inline SVG XML markup directly (e.g., `<svg viewBox="0 0 16 16"><path d="..."/></svg>`).
    pub fn source(mut self, svg_xml: impl Into<SharedString>) -> Self {
        self.inline_svg = Some(svg_xml.into());
        self
    }

    /// Sets an explicit tint color (falls back to `style.text_color` or inherited window text color).
    pub fn color(mut self, color: impl Into<Rgba>) -> Self {
        self.color = Some(color.into());
        self
    }

    /// Applies a 2D affine [`TransformationMatrix`] around the element's center.
    pub fn with_transformation(mut self, transformation: TransformationMatrix) -> Self {
        self.transformation = transformation;
        self
    }

    /// Convenience helper rotating this SVG clockwise by `radians` around its center.
    pub fn rotate(mut self, radians: f32) -> Self {
        self.transformation = TransformationMatrix::rotate(radians);
        self
    }
}

impl Styled for Svg {
    fn style(&mut self) -> &mut StyleRefinement {
        &mut self.style
    }
}

impl Element for Svg {
    type RequestLayoutState = Style;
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
        let lid = window.request_layout(&style, &[]);
        (lid, style)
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
        style: &mut Self::RequestLayoutState,
        _prepaint: &mut Self::PrepaintState,
        window: &mut Window,
        cx: &mut App,
    ) {
        if bounds.is_empty() || style.opacity <= 0.001 {
            return;
        }
        let tint = self
            .color
            .or(style.text_color)
            .unwrap_or_else(|| window.text_style_ref().color)
            .opacity(style.opacity);
        if tint.a <= 0.001 {
            return;
        }

        let rs = self.transformation.rotation_scale;
        let t = self.transformation.translation;
        let dx = bounds.origin.x.0 + t[0];
        let dy = bounds.origin.y.0 + t[1];

        let bytes: Cow<'_, [u8]> = if let Some(inline) = &self.inline_svg {
            Cow::Borrowed(inline.as_str().as_bytes())
        } else if let Some(path) = &self.path {
            match cx.asset_source().load(path.as_str()).ok().flatten() {
                Some(b) => b,
                None => return,
            }
        } else {
            return;
        };

        let cache_key = SvgCacheKey {
            bytes_hash: hash_bytes(bytes.as_ref()),
            bytes_len: bytes.len(),
            width_bits: bounds.size.width.0.to_bits(),
            height_bits: bounds.size.height.0.to_bits(),
            rs_bits: [
                rs[0][0].to_bits(),
                rs[0][1].to_bits(),
                rs[1][0].to_bits(),
                rs[1][1].to_bits(),
            ],
        };

        let cache = cx.svg_mesh_cache_mut();
        if let Some(entry) = cache.entries.get(&cache_key)
            && entry.source_bytes.as_slice() == bytes.as_ref()
        {
            paint_cached_svg_vertices(
                &entry.verts,
                dx,
                dy,
                tint,
                &mut cache.translated_scratch,
                window,
            );
            return;
        }

        let Ok(xml) = std::str::from_utf8(bytes.as_ref()) else {
            return;
        };
        let origin_bounds = Bounds::new(point(px(0.0), px(0.0)), bounds.size);
        let origin_xform = TransformationMatrix {
            rotation_scale: rs,
            translation: [0.0, 0.0],
        };
        let verts = tessellate_svg_xml(xml, origin_bounds, origin_xform);
        paint_cached_svg_vertices(&verts, dx, dy, tint, &mut cache.translated_scratch, window);
        cache.insert(cache_key, bytes.into_owned(), verts);
    }
}

/// Parses lightweight SVG icon markup and paints all vector shapes into `window` with analytical AA.
pub fn paint_svg_xml(
    xml: &str,
    bounds: Bounds<Pixels>,
    tint: Rgba,
    transformation: TransformationMatrix,
    window: &mut Window,
) {
    if tint.a <= 0.0001 || bounds.is_empty() {
        return;
    }
    let verts = tessellate_svg_xml(xml, bounds, transformation);
    if !verts.is_empty() {
        window
            .scene_mut()
            .insert_path_triangles(&verts, tint.to_array());
    }
}

fn tessellate_svg_xml(
    xml: &str,
    bounds: Bounds<Pixels>,
    transformation: TransformationMatrix,
) -> Vec<PathVertex> {
    let mut out_verts = Vec::new();
    let view_box = parse_view_box(xml).unwrap_or([0.0, 0.0, 24.0, 24.0]);
    let vb_w = view_box[2].max(1e-4);
    let vb_h = view_box[3].max(1e-4);
    let scale = (bounds.size.width.0 / vb_w).min(bounds.size.height.0 / vb_h);
    let off_x = bounds.origin.x.0 + (bounds.size.width.0 - vb_w * scale) * 0.5;
    let off_y = bounds.origin.y.0 + (bounds.size.height.0 - vb_h * scale) * 0.5;
    let cx = bounds.origin.x.0 + bounds.size.width.0 * 0.5;
    let cy = bounds.origin.y.0 + bounds.size.height.0 * 0.5;

    // Compose viewBox -> bounds mapping with user transformation about element center.
    let rs = transformation.rotation_scale;
    let t = transformation.translation;
    let to_screen = |x: f32, y: f32| -> [f32; 2] {
        let sx = off_x + (x - view_box[0]) * scale - cx;
        let sy = off_y + (y - view_box[1]) * scale - cy;
        [
            rs[0][0] * sx + rs[0][1] * sy + cx + t[0],
            rs[1][0] * sx + rs[1][1] * sy + cy + t[1],
        ]
    };
    let screen_scale = scale * (rs[0][0].hypot(rs[1][0]) + rs[0][1].hypot(rs[1][1])) * 0.5;
    let base_xform = PathTransform {
        m11: rs[0][0] * scale,
        m12: rs[0][1] * scale,
        m21: rs[1][0] * scale,
        m22: rs[1][1] * scale,
        tx: to_screen(0.0, 0.0)[0],
        ty: to_screen(0.0, 0.0)[1],
    };

    // Root-level default attributes on `<svg ...>`.
    let root_tag = extract_tag(xml, "svg").unwrap_or("");
    let root_fill = extract_attr(root_tag, "fill");
    let root_stroke = extract_attr(root_tag, "stroke");
    let root_stroke_w = extract_attr(root_tag, "stroke-width")
        .and_then(|s| s.trim_end_matches("px").parse::<f32>().ok())
        .unwrap_or(1.5);

    for (tag_name, attrs) in iter_svg_elements(xml) {
        let fill_attr = extract_attr(attrs, "fill").or(root_fill);
        let stroke_attr = extract_attr(attrs, "stroke").or(root_stroke);
        let wants_fill = match fill_attr {
            Some(v) => !v.eq_ignore_ascii_case("none"),
            None => stroke_attr.is_none(),
        };
        let wants_stroke = stroke_attr.is_some_and(|v| !v.eq_ignore_ascii_case("none"));
        let stroke_w = extract_attr(attrs, "stroke-width")
            .and_then(|s| s.trim_end_matches("px").parse::<f32>().ok())
            .unwrap_or(root_stroke_w)
            * screen_scale;
        let line_cap = match extract_attr(attrs, "stroke-linecap") {
            Some("round") => LineCap::Round,
            Some("square") => LineCap::Square,
            _ => LineCap::Butt,
        };
        let line_join = match extract_attr(attrs, "stroke-linejoin") {
            Some("round") => LineJoin::Round,
            Some("bevel") => LineJoin::Bevel,
            _ => LineJoin::Miter,
        };
        let fill_rule = match extract_attr(attrs, "fill-rule") {
            Some("evenodd") => FillRule::EvenOdd,
            _ => FillRule::NonZero,
        };

        let build_shape = |pb: &mut PathBuilder| match tag_name {
            "path" => {
                if let Some(d) = extract_attr(attrs, "d") {
                    parse_svg_path_d(d, pb);
                }
            }
            "circle" => {
                let cx = parse_f32_attr(attrs, "cx", 0.0);
                let cy = parse_f32_attr(attrs, "cy", 0.0);
                let r = parse_f32_attr(attrs, "r", 0.0);
                if r > 0.0 {
                    pb.circle(point(px(cx), px(cy)), px(r));
                }
            }
            "ellipse" => {
                let cx = parse_f32_attr(attrs, "cx", 0.0);
                let cy = parse_f32_attr(attrs, "cy", 0.0);
                let rx = parse_f32_attr(attrs, "rx", 0.0);
                let ry = parse_f32_attr(attrs, "ry", 0.0);
                if rx > 0.0 && ry > 0.0 {
                    pb.move_to(point(px(cx - rx), px(cy)));
                    pb.arc_to(
                        point(px(rx), px(ry)),
                        px(0.0),
                        false,
                        true,
                        point(px(cx + rx), px(cy)),
                    );
                    pb.arc_to(
                        point(px(rx), px(ry)),
                        px(0.0),
                        false,
                        true,
                        point(px(cx - rx), px(cy)),
                    );
                    pb.close();
                }
            }
            "rect" => {
                let x = parse_f32_attr(attrs, "x", 0.0);
                let y = parse_f32_attr(attrs, "y", 0.0);
                let w = parse_f32_attr(attrs, "width", 0.0);
                let h = parse_f32_attr(attrs, "height", 0.0);
                let rx = parse_f32_attr(attrs, "rx", 0.0).max(parse_f32_attr(attrs, "ry", 0.0));
                if w > 0.0 && h > 0.0 {
                    pb.rounded_rect(
                        Bounds::new(point(px(x), px(y)), crate::geometry::size(px(w), px(h))),
                        px(rx),
                    );
                }
            }
            "line" => {
                let x1 = parse_f32_attr(attrs, "x1", 0.0);
                let y1 = parse_f32_attr(attrs, "y1", 0.0);
                let x2 = parse_f32_attr(attrs, "x2", 0.0);
                let y2 = parse_f32_attr(attrs, "y2", 0.0);
                pb.move_to(point(px(x1), px(y1)));
                pb.line_to(point(px(x2), px(y2)));
            }
            "polyline" | "polygon" => {
                if let Some(raw_pts) = extract_attr(attrs, "points") {
                    let nums = parse_number_list(raw_pts);
                    let pts: Vec<Point<Pixels>> = nums
                        .as_chunks::<2>()
                        .0
                        .iter()
                        .map(|c| point(px(c[0]), px(c[1])))
                        .collect();
                    pb.add_polygon(&pts, tag_name == "polygon");
                }
            }
            _ => {}
        };

        if wants_fill && tag_name != "line" {
            let mut pb = PathBuilder::fill().with_style(PathStyle::Fill(FillOptions { fill_rule }));
            pb.transform(base_xform);
            build_shape(&mut pb);
            if let Ok(path) = pb.build() {
                out_verts.extend_from_slice(path.vertices());
            }
        }
        if wants_stroke && stroke_w > 0.0 {
            let mut pb =
                PathBuilder::stroke(px(stroke_w)).with_style(PathStyle::Stroke(StrokeOptions {
                    line_width: stroke_w,
                    line_cap,
                    line_join,
                    miter_limit: 4.0,
                }));
            pb.transform(base_xform);
            build_shape(&mut pb);
            if let Ok(path) = pb.build() {
                out_verts.extend_from_slice(path.vertices());
            }
        }
    }
    out_verts
}

fn parse_view_box(xml: &str) -> Option<[f32; 4]> {
    let svg_tag = extract_tag(xml, "svg")?;
    if let Some(vb) = extract_attr(svg_tag, "viewBox") {
        let nums = parse_number_list(vb);
        if nums.len() >= 4 {
            return Some([nums[0], nums[1], nums[2], nums[3]]);
        }
    }
    let w = extract_attr(svg_tag, "width")
        .and_then(|s| s.trim_end_matches("px").parse::<f32>().ok())?;
    let h = extract_attr(svg_tag, "height")
        .and_then(|s| s.trim_end_matches("px").parse::<f32>().ok())?;
    Some([0.0, 0.0, w, h])
}

fn extract_tag<'a>(xml: &'a str, tag: &str) -> Option<&'a str> {
    let bytes = xml.as_bytes();
    let tag_bytes = tag.as_bytes();
    let mut i = 0;
    while i + 1 + tag_bytes.len() <= bytes.len() {
        if bytes[i] == b'<' && &bytes[i + 1..i + 1 + tag_bytes.len()] == tag_bytes {
            let rest = &xml[i..];
            let end = rest.find('>')?;
            return Some(&rest[..=end]);
        }
        i += 1;
    }
    None
}

fn extract_attr<'a>(tag: &'a str, attr: &str) -> Option<&'a str> {
    let bytes = tag.as_bytes();
    let needle = attr.as_bytes();
    let mut i = 0;
    while i + needle.len() + 2 <= bytes.len() {
        if &bytes[i..i + needle.len()] == needle && (i == 0 || bytes[i - 1].is_ascii_whitespace()) {
            let mut j = i + needle.len();
            while j < bytes.len() && bytes[j].is_ascii_whitespace() {
                j += 1;
            }
            if j < bytes.len() && bytes[j] == b'=' {
                j += 1;
                while j < bytes.len() && bytes[j].is_ascii_whitespace() {
                    j += 1;
                }
                if j < bytes.len() && (bytes[j] == b'"' || bytes[j] == b'\'') {
                    let quote = bytes[j];
                    let val_start = j + 1;
                    let mut val_end = val_start;
                    while val_end < bytes.len() && bytes[val_end] != quote {
                        val_end += 1;
                    }
                    return Some(&tag[val_start..val_end]);
                }
            }
        }
        i += 1;
    }
    None
}

fn parse_f32_attr(attrs: &str, name: &str, default: f32) -> f32 {
    extract_attr(attrs, name)
        .and_then(|s| s.trim().trim_end_matches("px").parse::<f32>().ok())
        .unwrap_or(default)
}

fn iter_svg_elements(xml: &str) -> Vec<(&str, &str)> {
    let mut out = Vec::new();
    let mut rest = xml;
    while let Some(lt) = rest.find('<') {
        rest = &rest[lt + 1..];
        let Some(gt) = rest.find('>') else {
            break;
        };
        let inside = &rest[..gt];
        rest = &rest[gt + 1..];
        let trimmed = inside.trim_start();
        if trimmed.starts_with('/') || trimmed.starts_with('!') || trimmed.starts_with('?') {
            continue;
        }
        let name_end = trimmed
            .find(|c: char| c.is_ascii_whitespace() || c == '/')
            .unwrap_or(trimmed.len());
        let name = &trimmed[..name_end];
        if matches!(
            name,
            "path" | "circle" | "ellipse" | "rect" | "line" | "polyline" | "polygon"
        ) {
            out.push((name, &trimmed[name_end..]));
        }
    }
    out
}

fn parse_number_list(s: &str) -> Vec<f32> {
    let mut out = Vec::new();
    let mut p = PathDataParser::new(s);
    while let Some(v) = p.next_number() {
        out.push(v);
    }
    out
}

struct PathDataParser<'a> {
    bytes: &'a [u8],
    pos: usize,
}

impl<'a> PathDataParser<'a> {
    fn new(s: &'a str) -> Self {
        Self {
            bytes: s.as_bytes(),
            pos: 0,
        }
    }

    fn skip_ws_and_commas(&mut self) {
        while self.pos < self.bytes.len() {
            let b = self.bytes[self.pos];
            if b.is_ascii_whitespace() || b == b',' {
                self.pos += 1;
            } else {
                break;
            }
        }
    }

    fn peek_cmd(&mut self) -> Option<u8> {
        self.skip_ws_and_commas();
        let &b = self.bytes.get(self.pos)?;
        if b.is_ascii_alphabetic() {
            Some(b)
        } else {
            None
        }
    }

    fn next_number(&mut self) -> Option<f32> {
        self.skip_ws_and_commas();
        let start = self.pos;
        if self.pos >= self.bytes.len() {
            return None;
        }
        if matches!(self.bytes[self.pos], b'+' | b'-') {
            self.pos += 1;
        }
        let mut saw_digit = false;
        while self.pos < self.bytes.len() && self.bytes[self.pos].is_ascii_digit() {
            saw_digit = true;
            self.pos += 1;
        }
        if self.pos < self.bytes.len() && self.bytes[self.pos] == b'.' {
            self.pos += 1;
            while self.pos < self.bytes.len() && self.bytes[self.pos].is_ascii_digit() {
                saw_digit = true;
                self.pos += 1;
            }
        }
        if !saw_digit {
            self.pos = start;
            return None;
        }
        if self.pos < self.bytes.len() && matches!(self.bytes[self.pos], b'e' | b'E') {
            let exp_start = self.pos;
            self.pos += 1;
            if self.pos < self.bytes.len() && matches!(self.bytes[self.pos], b'+' | b'-') {
                self.pos += 1;
            }
            let mut exp_digits = false;
            while self.pos < self.bytes.len() && self.bytes[self.pos].is_ascii_digit() {
                exp_digits = true;
                self.pos += 1;
            }
            if !exp_digits {
                self.pos = exp_start;
            }
        }
        let slice = std::str::from_utf8(&self.bytes[start..self.pos]).ok()?;
        slice.parse::<f32>().ok()
    }

    fn next_flag(&mut self) -> Option<bool> {
        self.skip_ws_and_commas();
        let &b = self.bytes.get(self.pos)?;
        if b == b'0' || b == b'1' {
            self.pos += 1;
            Some(b == b'1')
        } else {
            None
        }
    }
}

/// Parses an SVG `d` attribute string into `PathBuilder` commands.
pub fn parse_svg_path_d(d: &str, pb: &mut PathBuilder) {
    let mut p = PathDataParser::new(d);
    let mut cur = [0.0_f32, 0.0_f32];
    let mut subpath_start = [0.0_f32, 0.0_f32];
    let mut last_cubic_ctrl: Option<[f32; 2]> = None;
    let mut last_quad_ctrl: Option<[f32; 2]> = None;
    let mut cmd: u8 = 0;

    while p.pos < p.bytes.len() {
        if let Some(c) = p.peek_cmd() {
            p.pos += 1;
            cmd = c;
        } else if cmd == 0 {
            break;
        }
        match cmd {
            b'M' | b'm' => {
                let Some(x) = p.next_number() else { break };
                let Some(y) = p.next_number() else { break };
                cur = if cmd == b'm' {
                    [cur[0] + x, cur[1] + y]
                } else {
                    [x, y]
                };
                subpath_start = cur;
                pb.move_to(point(px(cur[0]), px(cur[1])));
                last_cubic_ctrl = None;
                last_quad_ctrl = None;
                // Subsequent coordinate pairs after M/m are implicit L/l.
                cmd = if cmd == b'm' { b'l' } else { b'L' };
            }
            b'L' | b'l' => {
                let Some(x) = p.next_number() else { break };
                let Some(y) = p.next_number() else { break };
                cur = if cmd == b'l' {
                    [cur[0] + x, cur[1] + y]
                } else {
                    [x, y]
                };
                pb.line_to(point(px(cur[0]), px(cur[1])));
                last_cubic_ctrl = None;
                last_quad_ctrl = None;
            }
            b'H' | b'h' => {
                let Some(x) = p.next_number() else { break };
                cur[0] = if cmd == b'h' { cur[0] + x } else { x };
                pb.line_to(point(px(cur[0]), px(cur[1])));
                last_cubic_ctrl = None;
                last_quad_ctrl = None;
            }
            b'V' | b'v' => {
                let Some(y) = p.next_number() else { break };
                cur[1] = if cmd == b'v' { cur[1] + y } else { y };
                pb.line_to(point(px(cur[0]), px(cur[1])));
                last_cubic_ctrl = None;
                last_quad_ctrl = None;
            }
            b'C' | b'c' => {
                let Some(x1) = p.next_number() else { break };
                let Some(y1) = p.next_number() else { break };
                let Some(x2) = p.next_number() else { break };
                let Some(y2) = p.next_number() else { break };
                let Some(x) = p.next_number() else { break };
                let Some(y) = p.next_number() else { break };
                let (c1, c2, to) = if cmd == b'c' {
                    (
                        [cur[0] + x1, cur[1] + y1],
                        [cur[0] + x2, cur[1] + y2],
                        [cur[0] + x, cur[1] + y],
                    )
                } else {
                    ([x1, y1], [x2, y2], [x, y])
                };
                pb.cubic_bezier_to(
                    point(px(to[0]), px(to[1])),
                    point(px(c1[0]), px(c1[1])),
                    point(px(c2[0]), px(c2[1])),
                );
                cur = to;
                last_cubic_ctrl = Some(c2);
                last_quad_ctrl = None;
            }
            b'S' | b's' => {
                let Some(x2) = p.next_number() else { break };
                let Some(y2) = p.next_number() else { break };
                let Some(x) = p.next_number() else { break };
                let Some(y) = p.next_number() else { break };
                let c1 = match last_cubic_ctrl {
                    Some(prev) => [2.0 * cur[0] - prev[0], 2.0 * cur[1] - prev[1]],
                    None => cur,
                };
                let (c2, to) = if cmd == b's' {
                    ([cur[0] + x2, cur[1] + y2], [cur[0] + x, cur[1] + y])
                } else {
                    ([x2, y2], [x, y])
                };
                pb.cubic_bezier_to(
                    point(px(to[0]), px(to[1])),
                    point(px(c1[0]), px(c1[1])),
                    point(px(c2[0]), px(c2[1])),
                );
                cur = to;
                last_cubic_ctrl = Some(c2);
                last_quad_ctrl = None;
            }
            b'Q' | b'q' => {
                let Some(x1) = p.next_number() else { break };
                let Some(y1) = p.next_number() else { break };
                let Some(x) = p.next_number() else { break };
                let Some(y) = p.next_number() else { break };
                let (c1, to) = if cmd == b'q' {
                    ([cur[0] + x1, cur[1] + y1], [cur[0] + x, cur[1] + y])
                } else {
                    ([x1, y1], [x, y])
                };
                pb.curve_to(point(px(to[0]), px(to[1])), point(px(c1[0]), px(c1[1])));
                cur = to;
                last_quad_ctrl = Some(c1);
                last_cubic_ctrl = None;
            }
            b'T' | b't' => {
                let Some(x) = p.next_number() else { break };
                let Some(y) = p.next_number() else { break };
                let c1 = match last_quad_ctrl {
                    Some(prev) => [2.0 * cur[0] - prev[0], 2.0 * cur[1] - prev[1]],
                    None => cur,
                };
                let to = if cmd == b't' {
                    [cur[0] + x, cur[1] + y]
                } else {
                    [x, y]
                };
                pb.curve_to(point(px(to[0]), px(to[1])), point(px(c1[0]), px(c1[1])));
                cur = to;
                last_quad_ctrl = Some(c1);
                last_cubic_ctrl = None;
            }
            b'A' | b'a' => {
                let Some(rx) = p.next_number() else { break };
                let Some(ry) = p.next_number() else { break };
                let Some(rot) = p.next_number() else { break };
                let Some(large_arc) = p.next_flag() else {
                    break;
                };
                let Some(sweep) = p.next_flag() else { break };
                let Some(x) = p.next_number() else { break };
                let Some(y) = p.next_number() else { break };
                let to = if cmd == b'a' {
                    [cur[0] + x, cur[1] + y]
                } else {
                    [x, y]
                };
                pb.arc_to(
                    point(px(rx), px(ry)),
                    px(rot),
                    large_arc,
                    sweep,
                    point(px(to[0]), px(to[1])),
                );
                cur = to;
                last_cubic_ctrl = None;
                last_quad_ctrl = None;
            }
            b'Z' | b'z' => {
                pb.close();
                cur = subpath_start;
                last_cubic_ctrl = None;
                last_quad_ctrl = None;
                cmd = 0;
            }
            _ => break,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn svg_path_parser_handles_curves_arcs_and_close() {
        let mut pb = PathBuilder::stroke(px(1.5));
        parse_svg_path_d("M 2 12 C 6 2 18 2 22 12 A 10 10 0 0 1 2 12 Z", &mut pb);
        let path = pb.build().expect("svg path build");
        assert!(!path.is_empty());
        assert_eq!(path.vertices().len() % 3, 0);
    }

    #[test]
    fn scaled_viewbox_closed_contours_and_multi_strokes_match_unscaled_svg() {
        let bounds = Bounds::new(
            point(px(0.0), px(0.0)),
            crate::geometry::size(px(48.0), px(48.0)),
        );

        // Single closed contour, combined multi-contour fill, separate filled paths, and multi-subpath stroke.
        let pairs = [
            (
                r#"<svg viewBox="0 0 48 48"><path d="M8 8H16V16H8Z"/></svg>"#,
                r#"<svg viewBox="0 0 24 24"><path d="M4 4H8V8H4Z"/></svg>"#,
            ),
            (
                r#"<svg viewBox="0 0 48 48"><path d="M8 8H16V16H8Z M20 20H28V28H20Z"/></svg>"#,
                r#"<svg viewBox="0 0 24 24"><path d="M4 4H8V8H4Z M10 10H14V14H10Z"/></svg>"#,
            ),
            (
                r#"<svg viewBox="0 0 48 48"><path d="M8 8H16V16H8Z"/><path d="M20 20H28V28H20Z"/></svg>"#,
                r#"<svg viewBox="0 0 24 24"><path d="M4 4H8V8H4Z"/><path d="M10 10H14V14H10Z"/></svg>"#,
            ),
            (
                r#"<svg viewBox="0 0 48 48"><path fill="none" stroke="currentColor" stroke-width="2" d="M8 10H24 M8 22H24"/></svg>"#,
                r#"<svg viewBox="0 0 24 24"><path fill="none" stroke="currentColor" stroke-width="1" d="M4 5H12 M4 11H12"/></svg>"#,
            ),
        ];

        for (reference_xml, scaled_xml) in pairs {
            let ref_verts =
                tessellate_svg_xml(reference_xml, bounds, TransformationMatrix::IDENTITY);
            let scaled_verts =
                tessellate_svg_xml(scaled_xml, bounds, TransformationMatrix::IDENTITY);
            assert!(!ref_verts.is_empty());
            assert_eq!(ref_verts.len(), scaled_verts.len(), "xml={scaled_xml}");
            for (a, b) in ref_verts.iter().zip(scaled_verts.iter()) {
                assert!(
                    (a.x - b.x).abs() < 1e-4
                        && (a.y - b.y).abs() < 1e-4
                        && (a.aa_u - b.aa_u).abs() < 1e-4
                        && (a.aa_v - b.aa_v).abs() < 1e-4
                        && (a.aa_half_width - b.aa_half_width).abs() < 1e-4,
                    "vertex mismatch for {scaled_xml}: {a:?} vs {b:?}"
                );
            }
        }
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn scaled_viewbox_svg_matches_unscaled_pixels_offscreen_gl() {
        let Ok(mut renderer) = gedk_renderer::OffscreenGlRenderer::new() else {
            return;
        };
        let render_svg =
            |xml: &str, renderer: &mut gedk_renderer::OffscreenGlRenderer| -> Vec<u8> {
                let mut window = Window::new(
                    gedk_platform::WindowId::PRIMARY,
                    crate::geometry::size(px(160.0), px(160.0)),
                    1.0,
                );
                paint_svg_xml(
                    xml,
                    Bounds::new(
                        point(px(0.0), px(0.0)),
                        crate::geometry::size(px(48.0), px(48.0)),
                    ),
                    crate::color::white(),
                    TransformationMatrix::IDENTITY,
                    &mut window,
                );
                window.scene_mut().finish();
                renderer
                    .render_scene_to_rgba(window.scene(), 160, 160, 1.0, [0.0; 4])
                    .expect("offscreen SVG render")
            };

        let ref_rgba = render_svg(
            r#"<svg viewBox="0 0 48 48"><path d="M8 8H16V16H8Z M20 20H28V28H20Z"/></svg>"#,
            &mut renderer,
        );
        let scaled_rgba = render_svg(
            r#"<svg viewBox="0 0 24 24"><path d="M4 4H8V8H4Z M10 10H14V14H10Z"/></svg>"#,
            &mut renderer,
        );
        let differing = ref_rgba
            .as_chunks::<4>()
            .0
            .iter()
            .zip(scaled_rgba.as_chunks::<4>().0.iter())
            .filter(|(a, b)| a != b)
            .count();
        assert_eq!(
            differing, 0,
            "equivalent SVGs differed in {differing} pixels"
        );
    }
}
