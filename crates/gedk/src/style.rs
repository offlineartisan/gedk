//! `Style`, `StyleRefinement`, `Styled` fluent builder trait, and Taffy conversion.

use std::borrow::Cow;
use std::ops::Deref;
use std::sync::Arc;

use gedk_platform::CursorShape;

use crate::color::{Rgba, transparent_black};
use crate::element::IntoElement;
use crate::geometry::{Bounds, Corners, Edges, Length, Pixels, Point, Size, px};

/// Cheaply cloneable string with static or owned storage.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord, Default)]
pub struct SharedString(Cow<'static, str>);

impl SharedString {
    pub const fn new_static(s: &'static str) -> Self {
        Self(Cow::Borrowed(s))
    }

    pub fn as_str(&self) -> &str {
        self.0.as_ref()
    }
}

impl Deref for SharedString {
    type Target = str;

    fn deref(&self) -> &Self::Target {
        self.0.as_ref()
    }
}

impl AsRef<str> for SharedString {
    fn as_ref(&self) -> &str {
        self.0.as_ref()
    }
}

impl std::fmt::Display for SharedString {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

impl From<&'static str> for SharedString {
    fn from(s: &'static str) -> Self {
        Self(Cow::Borrowed(s))
    }
}

impl From<String> for SharedString {
    fn from(s: String) -> Self {
        Self(Cow::Owned(s))
    }
}

impl From<SharedString> for String {
    fn from(s: SharedString) -> Self {
        s.0.into_owned()
    }
}

/// CSS numeric font weight (100..=900).
#[derive(Debug, Copy, Clone, PartialEq)]
pub struct FontWeight(pub f32);

impl FontWeight {
    pub const THIN: Self = Self(100.0);
    pub const EXTRA_LIGHT: Self = Self(200.0);
    pub const LIGHT: Self = Self(300.0);
    pub const NORMAL: Self = Self(400.0);
    pub const MEDIUM: Self = Self(500.0);
    pub const SEMIBOLD: Self = Self(600.0);
    pub const BOLD: Self = Self(700.0);
    pub const EXTRA_BOLD: Self = Self(800.0);
    pub const BLACK: Self = Self(900.0);

    pub fn is_bold(self) -> bool {
        self.0 >= 600.0
    }
}

impl Default for FontWeight {
    fn default() -> Self {
        Self::NORMAL
    }
}

/// OpenType font feature tags and values (e.g., `("ss04", 1)`).
#[derive(Debug, Clone, PartialEq, Eq, Hash, Default)]
pub struct FontFeatures(pub Arc<Vec<(String, u32)>>);

impl FontFeatures {
    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    /// Formats as a comma-separated OpenType feature string (e.g., `"ss04=1,liga=1"`).
    pub fn to_harfbuzz_string(&self) -> Option<String> {
        if self.0.is_empty() {
            return None;
        }
        use std::fmt::Write as _;
        let mut out = String::with_capacity(self.0.len() * 8);
        for (i, (tag, val)) in self.0.iter().enumerate() {
            if i > 0 {
                out.push(',');
            }
            let _ = write!(&mut out, "{tag}={val}");
        }
        Some(out)
    }

    /// Invokes `f` with the formatted HarfBuzz feature string without heap allocation in the
    /// common case (total length <= 128 bytes).
    pub(crate) fn with_harfbuzz_str<R>(&self, f: impl FnOnce(Option<&str>) -> R) -> R {
        if self.0.is_empty() {
            return f(None);
        }
        use std::io::Write as _;
        let mut buf = [0u8; 128];
        let mut cursor = std::io::Cursor::new(&mut buf[..]);
        let mut fit = true;
        for (i, (tag, val)) in self.0.iter().enumerate() {
            if i > 0 && cursor.write_all(b",").is_err() {
                fit = false;
                break;
            }
            if write!(&mut cursor, "{tag}={val}").is_err() {
                fit = false;
                break;
            }
        }
        if fit {
            let len = cursor.position() as usize;
            if let Ok(s) = std::str::from_utf8(&buf[..len]) {
                return f(Some(s));
            }
        }
        let owned = self.to_harfbuzz_string();
        f(owned.as_deref())
    }
}

/// Font family, weight, and style used for text rendering.
#[derive(Debug, Clone, PartialEq)]
pub struct Font {
    pub family: SharedString,
    pub features: FontFeatures,
    pub weight: FontWeight,
}

impl Default for Font {
    fn default() -> Self {
        Self {
            family: SharedString::default(),
            features: FontFeatures::default(),
            weight: FontWeight::NORMAL,
        }
    }
}

/// Quad border style.
#[derive(Debug, Copy, Clone, PartialEq, Eq, Default)]
pub enum BorderStyle {
    #[default]
    Solid,
    Dashed,
}

impl BorderStyle {
    pub fn to_scene(self) -> gedk_platform::BorderStyle {
        match self {
            Self::Solid => gedk_platform::BorderStyle::Solid,
            Self::Dashed => gedk_platform::BorderStyle::Dashed,
        }
    }
}

/// Color interpolation space for linear gradients.
#[derive(Debug, Copy, Clone, PartialEq, Eq, Default)]
pub enum ColorSpace {
    #[default]
    Srgb,
    Oklab,
}

/// One stop in a linear gradient fill.
#[derive(Debug, Copy, Clone, PartialEq)]
pub struct LinearColorStop {
    pub color: Rgba,
    pub percentage: f32,
}

/// Constructs a [`LinearColorStop`] at `percentage` in `0.0..=1.0`.
pub fn linear_color_stop(color: impl Into<Rgba>, percentage: f32) -> LinearColorStop {
    LinearColorStop {
        color: color.into(),
        percentage: percentage.clamp(0.0, 1.0),
    }
}

/// Fill style for quads and divs: solid color, linear gradient, or pattern.
#[derive(Debug, Copy, Clone, PartialEq)]
pub enum Background {
    Solid(Rgba),
    LinearGradient {
        angle: f32,
        color_space: ColorSpace,
        stops: [LinearColorStop; 2],
    },
}

impl Background {
    pub fn to_scene(self, opacity: f32) -> gedk_platform::QuadBackground {
        match self {
            Self::Solid(c) => {
                gedk_platform::QuadBackground::Solid(c.opacity(opacity).to_array())
            }
            Self::LinearGradient {
                angle,
                color_space,
                stops,
            } => gedk_platform::QuadBackground::LinearGradient {
                angle_deg: angle,
                color_space: match color_space {
                    ColorSpace::Srgb => gedk_platform::GradientColorSpace::Srgb,
                    ColorSpace::Oklab => gedk_platform::GradientColorSpace::Oklab,
                },
                stops: [
                    gedk_platform::GradientStop {
                        color: stops[0].color.opacity(opacity).to_array(),
                        percentage: stops[0].percentage,
                    },
                    gedk_platform::GradientStop {
                        color: stops[1].color.opacity(opacity).to_array(),
                        percentage: stops[1].percentage,
                    },
                ],
            },
        }
    }
}

impl From<Rgba> for Background {
    fn from(c: Rgba) -> Self {
        Self::Solid(c)
    }
}

/// Constructs a 2-stop linear gradient [`Background`] with CSS angle (degrees, 0 = bottom-to-top).
pub fn linear_gradient(angle: f32, from: LinearColorStop, to: LinearColorStop) -> Background {
    Background::LinearGradient {
        angle,
        color_space: ColorSpace::Srgb,
        stops: [from, to],
    }
}

/// Immediate-mode GPU quad description.
#[derive(Debug, Copy, Clone, PartialEq)]
pub struct PaintQuad {
    pub bounds: Bounds<Pixels>,
    pub corner_radii: Corners<Pixels>,
    pub background: Rgba,
    pub border_widths: Edges<Pixels>,
    pub border_color: Rgba,
    pub border_style: BorderStyle,
}

/// Constructs a solid filled [`PaintQuad`].
pub fn fill(bounds: Bounds<Pixels>, background: impl Into<Rgba>) -> PaintQuad {
    PaintQuad {
        bounds,
        corner_radii: Corners::ZERO,
        background: background.into(),
        border_widths: Edges::ZERO,
        border_color: transparent_black(),
        border_style: BorderStyle::Solid,
    }
}

/// Constructs an outlined (transparent-fill) [`PaintQuad`] with a 1 px border.
pub fn outline(
    bounds: Bounds<Pixels>,
    border_color: impl Into<Rgba>,
    border_style: BorderStyle,
) -> PaintQuad {
    PaintQuad {
        bounds,
        corner_radii: Corners::ZERO,
        background: transparent_black(),
        border_widths: Edges::all(px(1.0)),
        border_color: border_color.into(),
        border_style,
    }
}

/// Constructs a full [`PaintQuad`] with explicit radii, fill, border widths, and border color.
pub fn quad(
    bounds: Bounds<Pixels>,
    corner_radii: Corners<Pixels>,
    background: impl Into<Rgba>,
    border_widths: Edges<Pixels>,
    border_color: impl Into<Rgba>,
    border_style: BorderStyle,
) -> PaintQuad {
    PaintQuad {
        bounds,
        corner_radii,
        background: background.into(),
        border_widths,
        border_color: border_color.into(),
        border_style,
    }
}

/// Container trait for appending child elements.
pub trait ParentElement: Sized {
    fn child(self, child: impl IntoElement) -> Self;
    fn children(self, children: impl IntoIterator<Item = impl IntoElement>) -> Self;
}

#[derive(Debug, Copy, Clone, PartialEq, Eq, Default)]
pub enum Display {
    #[default]
    Flex,
    Grid,
    Block,
    None,
}

#[derive(Debug, Copy, Clone, PartialEq, Eq, Default)]
pub enum Position {
    #[default]
    Relative,
    Absolute,
}

#[derive(Debug, Copy, Clone, PartialEq, Eq, Default)]
pub enum FlexDirection {
    #[default]
    Row,
    Column,
    RowReverse,
    ColumnReverse,
}

/// Text wrapping mode inherited by descendant [`crate::TextElement`] nodes.
#[derive(Debug, Copy, Clone, PartialEq, Eq, Default)]
pub enum WhiteSpace {
    /// Wrap lines at word boundaries (and break mid-word when a single word exceeds the container
    /// width), honoring explicit `\n` line breaks.
    #[default]
    Normal,
    /// Keep text on a single horizontal line without wrapping (unless explicit `\n` is present).
    Nowrap,
}

#[derive(Debug, Copy, Clone, PartialEq, Eq, Default)]
pub enum FlexWrap {
    #[default]
    NoWrap,
    Wrap,
    WrapReverse,
}

#[derive(Debug, Copy, Clone, PartialEq, Eq)]
pub enum AlignItems {
    Start,
    End,
    FlexStart,
    FlexEnd,
    Center,
    Baseline,
    Stretch,
}

#[derive(Debug, Copy, Clone, PartialEq, Eq)]
pub enum AlignContent {
    Start,
    End,
    FlexStart,
    FlexEnd,
    Center,
    Stretch,
    SpaceBetween,
    SpaceEvenly,
    SpaceAround,
}

#[derive(Debug, Copy, Clone, PartialEq, Eq)]
pub enum JustifyContent {
    Start,
    End,
    FlexStart,
    FlexEnd,
    Center,
    Stretch,
    SpaceBetween,
    SpaceEvenly,
    SpaceAround,
}

#[derive(Debug, Copy, Clone, PartialEq, Eq, Default)]
pub enum Overflow {
    #[default]
    Visible,
    Hidden,
    Scroll,
}

/// Drop or inset shadow specification using CSS conventions.
#[derive(Debug, Copy, Clone, PartialEq)]
pub struct BoxShadow {
    pub color: Rgba,
    pub offset: Point<Pixels>,
    pub blur_radius: Pixels,
    pub spread_radius: Pixels,
    pub inset: bool,
}

impl BoxShadow {
    pub const fn new(
        color: Rgba,
        offset_x: f32,
        offset_y: f32,
        blur_radius: f32,
        spread_radius: f32,
    ) -> Self {
        Self {
            color,
            offset: Point::new(Pixels(offset_x), Pixels(offset_y)),
            blur_radius: Pixels(blur_radius),
            spread_radius: Pixels(spread_radius),
            inset: false,
        }
    }

    pub const fn inset(mut self) -> Self {
        self.inset = true;
        self
    }
}

/// Underline decoration style (solid or wavy diagnostic squiggle).
#[derive(Debug, Copy, Clone, PartialEq)]
pub struct UnderlineStyle {
    pub thickness: Pixels,
    pub color: Option<Rgba>,
    pub wavy: bool,
}

impl Default for UnderlineStyle {
    fn default() -> Self {
        Self {
            thickness: px(1.5),
            color: None,
            wavy: false,
        }
    }
}

/// Resolved style for layout and painting.
#[derive(Debug, Clone, PartialEq)]
pub struct Style {
    pub display: Display,
    pub position: Position,
    pub overflow: Point<Overflow>,
    pub inset: Edges<Length>,
    pub size: Size<Length>,
    pub min_size: Size<Length>,
    pub max_size: Size<Length>,
    pub margin: Edges<Length>,
    pub padding: Edges<Length>,
    pub border_widths: Edges<Pixels>,
    pub corner_radii: Corners<Pixels>,
    pub flex_direction: FlexDirection,
    pub flex_wrap: FlexWrap,
    pub flex_grow: f32,
    pub flex_shrink: f32,
    pub flex_basis: Length,
    pub gap: Size<Length>,
    pub align_items: Option<AlignItems>,
    pub align_self: Option<AlignItems>,
    pub align_content: Option<AlignContent>,
    pub justify_content: Option<JustifyContent>,
    pub grid_cols: Option<u16>,
    pub grid_rows: Option<u16>,
    pub grid_col_span: Option<u16>,
    pub grid_row_span: Option<u16>,
    pub background: Option<Rgba>,
    pub background_fill: Option<Background>,
    pub border_color: Option<Rgba>,
    pub border_style: BorderStyle,
    pub box_shadow: Vec<BoxShadow>,
    pub opacity: f32,
    pub text_color: Option<Rgba>,
    pub font_size: Option<Pixels>,
    pub font_family: Option<SharedString>,
    pub font_weight: Option<FontWeight>,
    pub font_features: Option<FontFeatures>,
    pub underline: Option<UnderlineStyle>,
    pub white_space: Option<WhiteSpace>,
    pub line_height: Option<Pixels>,
    pub cursor_style: Option<CursorShape>,
}

impl Default for Style {
    fn default() -> Self {
        Self {
            display: Display::Flex,
            position: Position::Relative,
            overflow: Point::new(Overflow::Visible, Overflow::Visible),
            inset: Edges::all(Length::Auto),
            size: Size::new(Length::Auto, Length::Auto),
            min_size: Size::new(Length::Auto, Length::Auto),
            max_size: Size::new(Length::Auto, Length::Auto),
            margin: Edges::all(Length::ZERO),
            padding: Edges::all(Length::ZERO),
            border_widths: Edges::ZERO,
            corner_radii: Corners::ZERO,
            flex_direction: FlexDirection::Row,
            flex_wrap: FlexWrap::NoWrap,
            flex_grow: 0.0,
            flex_shrink: 1.0,
            flex_basis: Length::Auto,
            gap: Size::new(Length::ZERO, Length::ZERO),
            align_items: None,
            align_self: None,
            align_content: None,
            justify_content: None,
            grid_cols: None,
            grid_rows: None,
            grid_col_span: None,
            grid_row_span: None,
            background: None,
            background_fill: None,
            border_color: None,
            border_style: BorderStyle::Solid,
            box_shadow: Vec::new(),
            opacity: 1.0,
            text_color: None,
            font_size: None,
            font_family: None,
            font_weight: None,
            font_features: None,
            underline: None,
            white_space: None,
            line_height: None,
            cursor_style: None,
        }
    }
}

/// Partial style override applied on top of a base [`Style`] (used by `.hover()`, `.active()`, `.focus()`, and fluent builders).
#[derive(Debug, Clone, Default, PartialEq)]
pub struct StyleRefinement {
    pub display: Option<Display>,
    pub position: Option<Position>,
    pub overflow_x: Option<Overflow>,
    pub overflow_y: Option<Overflow>,
    pub inset: Edges<Option<Length>>,
    pub size: Size<Option<Length>>,
    pub min_size: Size<Option<Length>>,
    pub max_size: Size<Option<Length>>,
    pub margin: Edges<Option<Length>>,
    pub padding: Edges<Option<Length>>,
    pub border_widths: Edges<Option<Pixels>>,
    pub corner_radii: Corners<Option<Pixels>>,
    pub flex_direction: Option<FlexDirection>,
    pub flex_wrap: Option<FlexWrap>,
    pub flex_grow: Option<f32>,
    pub flex_shrink: Option<f32>,
    pub flex_basis: Option<Length>,
    pub gap: Size<Option<Length>>,
    pub align_items: Option<AlignItems>,
    pub align_self: Option<AlignItems>,
    pub align_content: Option<AlignContent>,
    pub justify_content: Option<JustifyContent>,
    pub grid_cols: Option<u16>,
    pub grid_rows: Option<u16>,
    pub grid_col_span: Option<u16>,
    pub grid_row_span: Option<u16>,
    pub background: Option<Rgba>,
    pub background_fill: Option<Background>,
    pub border_color: Option<Rgba>,
    pub border_style: Option<BorderStyle>,
    pub box_shadow: Option<Vec<BoxShadow>>,
    pub opacity: Option<f32>,
    pub text_color: Option<Rgba>,
    pub font_size: Option<Pixels>,
    pub font_family: Option<SharedString>,
    pub font_weight: Option<FontWeight>,
    pub font_features: Option<FontFeatures>,
    pub underline: Option<UnderlineStyle>,
    pub white_space: Option<WhiteSpace>,
    pub line_height: Option<Pixels>,
    pub cursor_style: Option<CursorShape>,
}

impl Style {
    /// Applies all set fields of `refinement` onto `self`.
    pub fn refine(&mut self, r: &StyleRefinement) {
        if let Some(v) = r.display {
            self.display = v;
        }
        if let Some(v) = r.position {
            self.position = v;
        }
        if let Some(v) = r.overflow_x {
            self.overflow.x = v;
        }
        if let Some(v) = r.overflow_y {
            self.overflow.y = v;
        }
        if let Some(v) = r.inset.top {
            self.inset.top = v;
        }
        if let Some(v) = r.inset.right {
            self.inset.right = v;
        }
        if let Some(v) = r.inset.bottom {
            self.inset.bottom = v;
        }
        if let Some(v) = r.inset.left {
            self.inset.left = v;
        }
        if let Some(v) = r.size.width {
            self.size.width = v;
        }
        if let Some(v) = r.size.height {
            self.size.height = v;
        }
        if let Some(v) = r.min_size.width {
            self.min_size.width = v;
        }
        if let Some(v) = r.min_size.height {
            self.min_size.height = v;
        }
        if let Some(v) = r.max_size.width {
            self.max_size.width = v;
        }
        if let Some(v) = r.max_size.height {
            self.max_size.height = v;
        }
        if let Some(v) = r.margin.top {
            self.margin.top = v;
        }
        if let Some(v) = r.margin.right {
            self.margin.right = v;
        }
        if let Some(v) = r.margin.bottom {
            self.margin.bottom = v;
        }
        if let Some(v) = r.margin.left {
            self.margin.left = v;
        }
        if let Some(v) = r.padding.top {
            self.padding.top = v;
        }
        if let Some(v) = r.padding.right {
            self.padding.right = v;
        }
        if let Some(v) = r.padding.bottom {
            self.padding.bottom = v;
        }
        if let Some(v) = r.padding.left {
            self.padding.left = v;
        }
        if let Some(v) = r.border_widths.top {
            self.border_widths.top = v;
        }
        if let Some(v) = r.border_widths.right {
            self.border_widths.right = v;
        }
        if let Some(v) = r.border_widths.bottom {
            self.border_widths.bottom = v;
        }
        if let Some(v) = r.border_widths.left {
            self.border_widths.left = v;
        }
        if let Some(v) = r.corner_radii.top_left {
            self.corner_radii.top_left = v;
        }
        if let Some(v) = r.corner_radii.top_right {
            self.corner_radii.top_right = v;
        }
        if let Some(v) = r.corner_radii.bottom_right {
            self.corner_radii.bottom_right = v;
        }
        if let Some(v) = r.corner_radii.bottom_left {
            self.corner_radii.bottom_left = v;
        }
        if let Some(v) = r.flex_direction {
            self.flex_direction = v;
        }
        if let Some(v) = r.flex_wrap {
            self.flex_wrap = v;
        }
        if let Some(v) = r.flex_grow {
            self.flex_grow = v;
        }
        if let Some(v) = r.flex_shrink {
            self.flex_shrink = v;
        }
        if let Some(v) = r.flex_basis {
            self.flex_basis = v;
        }
        if let Some(v) = r.gap.width {
            self.gap.width = v;
        }
        if let Some(v) = r.gap.height {
            self.gap.height = v;
        }
        if r.align_items.is_some() {
            self.align_items = r.align_items;
        }
        if r.align_self.is_some() {
            self.align_self = r.align_self;
        }
        if r.align_content.is_some() {
            self.align_content = r.align_content;
        }
        if r.justify_content.is_some() {
            self.justify_content = r.justify_content;
        }
        if r.grid_cols.is_some() {
            self.grid_cols = r.grid_cols;
        }
        if r.grid_rows.is_some() {
            self.grid_rows = r.grid_rows;
        }
        if r.grid_col_span.is_some() {
            self.grid_col_span = r.grid_col_span;
        }
        if r.grid_row_span.is_some() {
            self.grid_row_span = r.grid_row_span;
        }
        if r.background.is_some() {
            self.background = r.background;
            self.background_fill = None;
        }
        if r.background_fill.is_some() {
            self.background_fill = r.background_fill;
        }
        if r.border_color.is_some() {
            self.border_color = r.border_color;
        }
        if let Some(bs) = r.border_style {
            self.border_style = bs;
        }
        if let Some(shadows) = &r.box_shadow {
            self.box_shadow = shadows.clone();
        }
        if let Some(v) = r.opacity {
            self.opacity = v;
        }
        if r.text_color.is_some() {
            self.text_color = r.text_color;
        }
        if r.font_size.is_some() {
            self.font_size = r.font_size;
        }
        if let Some(fam) = &r.font_family {
            self.font_family = Some(fam.clone());
        }
        if let Some(w) = r.font_weight {
            self.font_weight = Some(w);
        }
        if let Some(ff) = &r.font_features {
            self.font_features = Some(ff.clone());
        }
        if r.underline.is_some() {
            self.underline = r.underline;
        }
        if r.white_space.is_some() {
            self.white_space = r.white_space;
        }
        if r.line_height.is_some() {
            self.line_height = r.line_height;
        }
        if r.cursor_style.is_some() {
            self.cursor_style = r.cursor_style;
        }
    }

    pub fn from_refinement(r: &StyleRefinement) -> Self {
        let mut s = Self::default();
        s.refine(r);
        s
    }

    /// Builds a [`Style`] from `r`, moving heap-owned fields (`box_shadow`, `font_family`,
    /// `font_features`) out of `r` instead of cloning them.
    pub(crate) fn from_refinement_take(r: &mut StyleRefinement) -> Self {
        let mut s = Self::default();
        let shadows = r.box_shadow.take();
        let font_family = r.font_family.take();
        let font_features = r.font_features.take();
        s.refine(r);
        if let Some(sh) = shadows {
            s.box_shadow = sh;
        }
        if let Some(fam) = font_family {
            s.font_family = Some(fam);
        }
        if let Some(ff) = font_features {
            s.font_features = Some(ff);
        }
        s
    }

    /// Converts this style into a [`taffy::Style`] for Flexbox / CSS Grid layout computation.
    pub fn to_taffy_style(&self) -> taffy::Style {
        use taffy::prelude as t;

        fn dim(l: Length) -> t::Dimension {
            match l {
                Length::Auto => t::Dimension::auto(),
                Length::Px(v) => t::Dimension::length(v),
                Length::Percent(v) => t::Dimension::percent(v),
            }
        }
        fn lp(l: Length) -> t::LengthPercentage {
            match l {
                Length::Auto => t::LengthPercentage::length(0.0),
                Length::Px(v) => t::LengthPercentage::length(v),
                Length::Percent(v) => t::LengthPercentage::percent(v),
            }
        }
        fn lpa(l: Length) -> t::LengthPercentageAuto {
            match l {
                Length::Auto => t::LengthPercentageAuto::auto(),
                Length::Px(v) => t::LengthPercentageAuto::length(v),
                Length::Percent(v) => t::LengthPercentageAuto::percent(v),
            }
        }
        fn ov(o: Overflow) -> taffy::Overflow {
            match o {
                Overflow::Visible => taffy::Overflow::Visible,
                Overflow::Hidden => taffy::Overflow::Hidden,
                Overflow::Scroll => taffy::Overflow::Scroll,
            }
        }
        fn map_align_items(a: AlignItems) -> taffy::AlignItems {
            match a {
                AlignItems::Start => taffy::AlignItems::START,
                AlignItems::End => taffy::AlignItems::END,
                AlignItems::FlexStart => taffy::AlignItems::FLEX_START,
                AlignItems::FlexEnd => taffy::AlignItems::FLEX_END,
                AlignItems::Center => taffy::AlignItems::CENTER,
                AlignItems::Baseline => taffy::AlignItems::BASELINE,
                AlignItems::Stretch => taffy::AlignItems::STRETCH,
            }
        }

        let mut ts = t::Style {
            display: match self.display {
                Display::Flex => t::Display::Flex,
                Display::Grid => t::Display::Grid,
                Display::Block => t::Display::Block,
                Display::None => t::Display::None,
            },
            position: match self.position {
                Position::Relative => t::Position::Relative,
                Position::Absolute => t::Position::Absolute,
            },
            overflow: taffy::Point {
                x: ov(self.overflow.x),
                y: ov(self.overflow.y),
            },
            inset: t::Rect {
                top: lpa(self.inset.top),
                right: lpa(self.inset.right),
                bottom: lpa(self.inset.bottom),
                left: lpa(self.inset.left),
            },
            size: t::Size {
                width: dim(self.size.width),
                height: dim(self.size.height),
            },
            min_size: t::Size {
                width: lpa(self.min_size.width),
                height: lpa(self.min_size.height),
            },
            max_size: t::Size {
                width: lpa(self.max_size.width),
                height: lpa(self.max_size.height),
            },
            margin: t::Rect {
                top: lpa(self.margin.top),
                right: lpa(self.margin.right),
                bottom: lpa(self.margin.bottom),
                left: lpa(self.margin.left),
            },
            padding: t::Rect {
                top: lp(self.padding.top),
                right: lp(self.padding.right),
                bottom: lp(self.padding.bottom),
                left: lp(self.padding.left),
            },
            border: t::Rect {
                top: t::LengthPercentage::length(self.border_widths.top.0),
                right: t::LengthPercentage::length(self.border_widths.right.0),
                bottom: t::LengthPercentage::length(self.border_widths.bottom.0),
                left: t::LengthPercentage::length(self.border_widths.left.0),
            },
            flex_direction: match self.flex_direction {
                FlexDirection::Row => t::FlexDirection::Row,
                FlexDirection::Column => t::FlexDirection::Column,
                FlexDirection::RowReverse => t::FlexDirection::RowReverse,
                FlexDirection::ColumnReverse => t::FlexDirection::ColumnReverse,
            },
            flex_wrap: match self.flex_wrap {
                FlexWrap::NoWrap => t::FlexWrap::NoWrap,
                FlexWrap::Wrap => t::FlexWrap::Wrap,
                FlexWrap::WrapReverse => t::FlexWrap::WrapReverse,
            },
            flex_grow: self.flex_grow,
            flex_shrink: self.flex_shrink,
            flex_basis: dim(self.flex_basis),
            gap: t::Size {
                width: lp(self.gap.width),
                height: lp(self.gap.height),
            },
            align_items: self
                .align_items
                .map(map_align_items)
                .unwrap_or(taffy::AlignItems::NORMAL),
            align_self: self.align_self.map(map_align_items),
            align_content: self
                .align_content
                .map(|a| match a {
                    AlignContent::Start => taffy::AlignContent::START,
                    AlignContent::End => taffy::AlignContent::END,
                    AlignContent::FlexStart => taffy::AlignContent::FLEX_START,
                    AlignContent::FlexEnd => taffy::AlignContent::FLEX_END,
                    AlignContent::Center => taffy::AlignContent::CENTER,
                    AlignContent::Stretch => taffy::AlignContent::STRETCH,
                    AlignContent::SpaceBetween => taffy::AlignContent::SPACE_BETWEEN,
                    AlignContent::SpaceEvenly => taffy::AlignContent::SPACE_EVENLY,
                    AlignContent::SpaceAround => taffy::AlignContent::SPACE_AROUND,
                })
                .unwrap_or(taffy::AlignContent::NORMAL),
            justify_content: self
                .justify_content
                .map(|j| match j {
                    JustifyContent::Start => taffy::JustifyContent::START,
                    JustifyContent::End => taffy::JustifyContent::END,
                    JustifyContent::FlexStart => taffy::JustifyContent::FLEX_START,
                    JustifyContent::FlexEnd => taffy::JustifyContent::FLEX_END,
                    JustifyContent::Center => taffy::JustifyContent::CENTER,
                    JustifyContent::Stretch => taffy::JustifyContent::STRETCH,
                    JustifyContent::SpaceBetween => taffy::JustifyContent::SPACE_BETWEEN,
                    JustifyContent::SpaceEvenly => taffy::JustifyContent::SPACE_EVENLY,
                    JustifyContent::SpaceAround => taffy::JustifyContent::SPACE_AROUND,
                })
                .unwrap_or(taffy::JustifyContent::NORMAL),
            ..Default::default()
        };

        if let Some(cols) = self.grid_cols {
            ts.grid_template_columns = (0..cols).map(|_| t::fr(1.0)).collect();
        }
        if let Some(rows) = self.grid_rows {
            ts.grid_template_rows = (0..rows).map(|_| t::fr(1.0)).collect();
        }
        if let Some(span) = self.grid_col_span {
            ts.grid_column = t::Line {
                start: t::GridPlacement::Auto,
                end: t::GridPlacement::Span(span),
            };
        }
        if let Some(span) = self.grid_row_span {
            ts.grid_row = t::Line {
                start: t::GridPlacement::Auto,
                end: t::GridPlacement::Span(span),
            };
        }

        ts
    }
}

/// Ergonomic Tailwind-inspired fluent styling trait implemented by [`StyleRefinement`] and [`crate::Div`].
pub trait Styled: Sized {
    fn style(&mut self) -> &mut StyleRefinement;

    // ---- Display & Position ----
    fn flex(mut self) -> Self {
        self.style().display = Some(Display::Flex);
        self
    }
    fn grid(mut self) -> Self {
        self.style().display = Some(Display::Grid);
        self
    }
    fn block(mut self) -> Self {
        self.style().display = Some(Display::Block);
        self
    }
    fn hidden(mut self) -> Self {
        self.style().display = Some(Display::None);
        self
    }
    fn relative(mut self) -> Self {
        self.style().position = Some(Position::Relative);
        self
    }
    fn absolute(mut self) -> Self {
        self.style().position = Some(Position::Absolute);
        self
    }
    fn top(mut self, v: impl Into<Length>) -> Self {
        self.style().inset.top = Some(v.into());
        self
    }
    fn right(mut self, v: impl Into<Length>) -> Self {
        self.style().inset.right = Some(v.into());
        self
    }
    fn bottom(mut self, v: impl Into<Length>) -> Self {
        self.style().inset.bottom = Some(v.into());
        self
    }
    fn left(mut self, v: impl Into<Length>) -> Self {
        self.style().inset.left = Some(v.into());
        self
    }
    fn top_0(self) -> Self {
        self.top(Length::ZERO)
    }
    fn right_0(self) -> Self {
        self.right(Length::ZERO)
    }
    fn bottom_0(self) -> Self {
        self.bottom(Length::ZERO)
    }
    fn left_0(self) -> Self {
        self.left(Length::ZERO)
    }
    fn inset_0(mut self) -> Self {
        let s = self.style();
        s.inset = Edges::all(Some(Length::ZERO));
        self
    }

    // ---- Flex & Grid ----
    fn flex_row(mut self) -> Self {
        self.style().flex_direction = Some(FlexDirection::Row);
        self
    }
    fn flex_col(mut self) -> Self {
        self.style().flex_direction = Some(FlexDirection::Column);
        self
    }
    fn flex_row_reverse(mut self) -> Self {
        self.style().flex_direction = Some(FlexDirection::RowReverse);
        self
    }
    fn flex_col_reverse(mut self) -> Self {
        self.style().flex_direction = Some(FlexDirection::ColumnReverse);
        self
    }
    fn flex_wrap(mut self) -> Self {
        self.style().flex_wrap = Some(FlexWrap::Wrap);
        self
    }
    fn flex_1(mut self) -> Self {
        let s = self.style();
        s.flex_grow = Some(1.0);
        s.flex_shrink = Some(1.0);
        s.flex_basis = Some(Length::Percent(0.0));
        self
    }
    fn flex_basis(mut self, basis: impl Into<Length>) -> Self {
        self.style().flex_basis = Some(basis.into());
        self
    }
    fn flex_grow(mut self) -> Self {
        self.style().flex_grow = Some(1.0);
        self
    }

    fn flex_grow_factor(mut self, grow: f32) -> Self {
        self.style().flex_grow = Some(grow);
        self
    }
    fn flex_grow_0(mut self) -> Self {
        self.style().flex_grow = Some(0.0);
        self
    }
    fn flex_grow_1(mut self) -> Self {
        self.style().flex_grow = Some(1.0);
        self
    }
    fn flex_shrink_0(mut self) -> Self {
        self.style().flex_shrink = Some(0.0);
        self
    }
    fn flex_shrink_1(mut self) -> Self {
        self.style().flex_shrink = Some(1.0);
        self
    }
    fn grid_cols(mut self, cols: u16) -> Self {
        let s = self.style();
        s.display = Some(Display::Grid);
        s.grid_cols = Some(cols);
        self
    }
    fn grid_rows(mut self, rows: u16) -> Self {
        let s = self.style();
        s.display = Some(Display::Grid);
        s.grid_rows = Some(rows);
        self
    }
    fn col_span(mut self, span: u16) -> Self {
        self.style().grid_col_span = Some(span);
        self
    }
    fn row_span(mut self, span: u16) -> Self {
        self.style().grid_row_span = Some(span);
        self
    }
    fn items_start(mut self) -> Self {
        self.style().align_items = Some(AlignItems::FlexStart);
        self
    }
    fn items_center(mut self) -> Self {
        self.style().align_items = Some(AlignItems::Center);
        self
    }
    fn items_end(mut self) -> Self {
        self.style().align_items = Some(AlignItems::FlexEnd);
        self
    }
    fn items_stretch(mut self) -> Self {
        self.style().align_items = Some(AlignItems::Stretch);
        self
    }
    fn justify_start(mut self) -> Self {
        self.style().justify_content = Some(JustifyContent::FlexStart);
        self
    }
    fn justify_center(mut self) -> Self {
        self.style().justify_content = Some(JustifyContent::Center);
        self
    }
    fn justify_end(mut self) -> Self {
        self.style().justify_content = Some(JustifyContent::FlexEnd);
        self
    }
    fn justify_between(mut self) -> Self {
        self.style().justify_content = Some(JustifyContent::SpaceBetween);
        self
    }
    fn justify_around(mut self) -> Self {
        self.style().justify_content = Some(JustifyContent::SpaceAround);
        self
    }
    fn gap(mut self, v: impl Into<Length>) -> Self {
        let l = v.into();
        self.style().gap = Size::new(Some(l), Some(l));
        self
    }
    fn gap_x(mut self, v: impl Into<Length>) -> Self {
        self.style().gap.width = Some(v.into());
        self
    }
    fn gap_y(mut self, v: impl Into<Length>) -> Self {
        self.style().gap.height = Some(v.into());
        self
    }

    // ---- Sizing ----
    fn w(mut self, v: impl Into<Length>) -> Self {
        self.style().size.width = Some(v.into());
        self
    }
    fn h(mut self, v: impl Into<Length>) -> Self {
        self.style().size.height = Some(v.into());
        self
    }
    fn size(mut self, v: impl Into<Length>) -> Self {
        let l = v.into();
        self.style().size = Size::new(Some(l), Some(l));
        self
    }
    fn w_full(mut self) -> Self {
        self.style().size.width = Some(Length::FULL);
        self
    }
    fn h_full(mut self) -> Self {
        self.style().size.height = Some(Length::FULL);
        self
    }
    fn size_full(mut self) -> Self {
        self.style().size = Size::new(Some(Length::FULL), Some(Length::FULL));
        self
    }
    fn min_w(mut self, v: impl Into<Length>) -> Self {
        self.style().min_size.width = Some(v.into());
        self
    }
    fn min_h(mut self, v: impl Into<Length>) -> Self {
        self.style().min_size.height = Some(v.into());
        self
    }
    fn max_w(mut self, v: impl Into<Length>) -> Self {
        self.style().max_size.width = Some(v.into());
        self
    }
    fn max_h(mut self, v: impl Into<Length>) -> Self {
        self.style().max_size.height = Some(v.into());
        self
    }
    fn max_w_full(self) -> Self {
        self.max_w(Length::FULL)
    }
    fn max_h_full(self) -> Self {
        self.max_h(Length::FULL)
    }

    // ---- Padding & Margin ----
    fn p(mut self, v: impl Into<Length>) -> Self {
        let l = v.into();
        self.style().padding = Edges::all(Some(l));
        self
    }
    fn px(mut self, v: impl Into<Length>) -> Self {
        let l = v.into();
        let s = self.style();
        s.padding.left = Some(l);
        s.padding.right = Some(l);
        self
    }
    fn py(mut self, v: impl Into<Length>) -> Self {
        let l = v.into();
        let s = self.style();
        s.padding.top = Some(l);
        s.padding.bottom = Some(l);
        self
    }
    fn pt(mut self, v: impl Into<Length>) -> Self {
        self.style().padding.top = Some(v.into());
        self
    }
    fn pr(mut self, v: impl Into<Length>) -> Self {
        self.style().padding.right = Some(v.into());
        self
    }
    fn pb(mut self, v: impl Into<Length>) -> Self {
        self.style().padding.bottom = Some(v.into());
        self
    }
    fn pl(mut self, v: impl Into<Length>) -> Self {
        self.style().padding.left = Some(v.into());
        self
    }
    fn m(mut self, v: impl Into<Length>) -> Self {
        let l = v.into();
        self.style().margin = Edges::all(Some(l));
        self
    }
    fn mx(mut self, v: impl Into<Length>) -> Self {
        let l = v.into();
        let s = self.style();
        s.margin.left = Some(l);
        s.margin.right = Some(l);
        self
    }
    fn my(mut self, v: impl Into<Length>) -> Self {
        let l = v.into();
        let s = self.style();
        s.margin.top = Some(l);
        s.margin.bottom = Some(l);
        self
    }
    fn mt(mut self, v: impl Into<Length>) -> Self {
        self.style().margin.top = Some(v.into());
        self
    }
    fn mr(mut self, v: impl Into<Length>) -> Self {
        self.style().margin.right = Some(v.into());
        self
    }
    fn mb(mut self, v: impl Into<Length>) -> Self {
        self.style().margin.bottom = Some(v.into());
        self
    }
    fn ml(mut self, v: impl Into<Length>) -> Self {
        self.style().margin.left = Some(v.into());
        self
    }

    // ---- Visual: background, border, radii, shadow, overflow, opacity ----
    fn bg(mut self, color: impl Into<Rgba>) -> Self {
        self.style().background = Some(color.into());
        self
    }
    fn border_color(mut self, color: impl Into<Rgba>) -> Self {
        self.style().border_color = Some(color.into());
        self
    }
    fn border(mut self, width: Pixels) -> Self {
        self.style().border_widths = Edges::all(Some(width));
        self
    }
    fn border_1(self) -> Self {
        self.border(px(1.0))
    }
    fn border_2(self) -> Self {
        self.border(px(2.0))
    }
    fn border_t_1(self) -> Self {
        self.border_t(px(1.0))
    }
    fn border_r_1(self) -> Self {
        self.border_r(px(1.0))
    }
    fn border_b_1(self) -> Self {
        self.border_b(px(1.0))
    }
    fn border_l_1(self) -> Self {
        self.border_l(px(1.0))
    }
    fn border_t(mut self, width: Pixels) -> Self {
        self.style().border_widths.top = Some(width);
        self
    }
    fn border_r(mut self, width: Pixels) -> Self {
        self.style().border_widths.right = Some(width);
        self
    }
    fn border_b(mut self, width: Pixels) -> Self {
        self.style().border_widths.bottom = Some(width);
        self
    }
    fn border_l(mut self, width: Pixels) -> Self {
        self.style().border_widths.left = Some(width);
        self
    }
    fn rounded(mut self, radius: Pixels) -> Self {
        self.style().corner_radii = Corners::all(Some(radius));
        self
    }
    fn rounded_sm(self) -> Self {
        self.rounded(px(4.0))
    }
    fn rounded_md(self) -> Self {
        self.rounded(px(8.0))
    }
    fn rounded_lg(self) -> Self {
        self.rounded(px(12.0))
    }
    fn rounded_full(self) -> Self {
        self.rounded(px(9999.0))
    }
    fn rounded_tl(mut self, r: Pixels) -> Self {
        self.style().corner_radii.top_left = Some(r);
        self
    }
    fn rounded_tr(mut self, r: Pixels) -> Self {
        self.style().corner_radii.top_right = Some(r);
        self
    }
    fn rounded_br(mut self, r: Pixels) -> Self {
        self.style().corner_radii.bottom_right = Some(r);
        self
    }
    fn rounded_bl(mut self, r: Pixels) -> Self {
        self.style().corner_radii.bottom_left = Some(r);
        self
    }
    fn border_dashed(mut self) -> Self {
        self.style().border_style = Some(BorderStyle::Dashed);
        self
    }
    fn border_solid(mut self) -> Self {
        self.style().border_style = Some(BorderStyle::Solid);
        self
    }
    fn bg_fill(mut self, fill: Background) -> Self {
        self.style().background_fill = Some(fill);
        self
    }
    fn shadow(mut self, shadows: Vec<BoxShadow>) -> Self {
        self.style().box_shadow = Some(shadows);
        self
    }
    fn shadow_sm(self) -> Self {
        self.shadow(vec![BoxShadow::new(
            Rgba::new(0.0, 0.0, 0.0, 0.20),
            0.0,
            2.0,
            4.0,
            0.0,
        )])
    }
    fn shadow_md(self) -> Self {
        self.shadow(vec![BoxShadow::new(
            Rgba::new(0.0, 0.0, 0.0, 0.28),
            0.0,
            4.0,
            12.0,
            0.0,
        )])
    }
    fn shadow_lg(self) -> Self {
        self.shadow(vec![BoxShadow::new(
            Rgba::new(0.0, 0.0, 0.0, 0.36),
            0.0,
            8.0,
            24.0,
            0.0,
        )])
    }
    fn overflow_hidden(mut self) -> Self {
        let s = self.style();
        s.overflow_x = Some(Overflow::Hidden);
        s.overflow_y = Some(Overflow::Hidden);
        self
    }
    fn overflow_x_hidden(mut self) -> Self {
        self.style().overflow_x = Some(Overflow::Hidden);
        self
    }
    fn overflow_y_hidden(mut self) -> Self {
        self.style().overflow_y = Some(Overflow::Hidden);
        self
    }
    fn overflow_scroll(mut self) -> Self {
        let s = self.style();
        s.overflow_x = Some(Overflow::Scroll);
        s.overflow_y = Some(Overflow::Scroll);
        self
    }
    fn overflow_x_scroll(mut self) -> Self {
        self.style().overflow_x = Some(Overflow::Scroll);
        self
    }
    fn overflow_y_scroll(mut self) -> Self {
        self.style().overflow_y = Some(Overflow::Scroll);
        self
    }
    fn opacity(mut self, value: f32) -> Self {
        self.style().opacity = Some(value.clamp(0.0, 1.0));
        self
    }

    // ---- Text & Cursor ----
    fn text_color(mut self, color: impl Into<Rgba>) -> Self {
        self.style().text_color = Some(color.into());
        self
    }
    fn text_size(mut self, size: Pixels) -> Self {
        self.style().font_size = Some(size);
        self
    }
    fn font_family(mut self, family: impl Into<SharedString>) -> Self {
        self.style().font_family = Some(family.into());
        self
    }
    fn font_weight(mut self, weight: FontWeight) -> Self {
        self.style().font_weight = Some(weight);
        self
    }
    fn font_features(mut self, features: FontFeatures) -> Self {
        self.style().font_features = Some(features);
        self
    }
    fn font(mut self, font: Font) -> Self {
        let s = self.style();
        if !font.family.is_empty() {
            s.font_family = Some(font.family.into());
        }
        s.font_weight = Some(font.weight);
        if !font.features.is_empty() {
            s.font_features = Some(font.features);
        }
        self
    }
    fn whitespace_nowrap(mut self) -> Self {
        self.style().white_space = Some(WhiteSpace::Nowrap);
        self
    }
    fn whitespace_normal(mut self) -> Self {
        self.style().white_space = Some(WhiteSpace::Normal);
        self
    }
    fn line_height(mut self, height: Pixels) -> Self {
        self.style().line_height = Some(height);
        self
    }
    fn underline(mut self) -> Self {
        self.style().underline = Some(UnderlineStyle::default());
        self
    }
    fn underline_wavy(mut self, color: impl Into<Rgba>) -> Self {
        self.style().underline = Some(UnderlineStyle {
            thickness: px(1.5),
            color: Some(color.into()),
            wavy: true,
        });
        self
    }
    fn cursor(mut self, shape: CursorShape) -> Self {
        self.style().cursor_style = Some(shape);
        self
    }
    fn cursor_pointer(self) -> Self {
        self.cursor(CursorShape::PointingHand)
    }
    fn cursor_text(self) -> Self {
        self.cursor(CursorShape::IBeam)
    }
}

impl Styled for StyleRefinement {
    fn style(&mut self) -> &mut StyleRefinement {
        self
    }
}
