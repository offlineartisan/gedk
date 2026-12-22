//! 2D geometric primitives in logical pixel coordinates.

use std::ops::{Add, AddAssign, Div, Mul, Neg, Sub, SubAssign};

use gedk_platform::{Corners as SceneCorners, Edges as SceneEdges, Rect};

/// Logical pixel length.
#[derive(Debug, Copy, Clone, PartialEq, PartialOrd, Default)]
pub struct Pixels(pub f32);

impl Pixels {
    pub const ZERO: Self = Self(0.0);

    pub const fn new(value: f32) -> Self {
        Self(value)
    }

    pub fn max(self, other: Self) -> Self {
        Self(self.0.max(other.0))
    }

    pub fn min(self, other: Self) -> Self {
        Self(self.0.min(other.0))
    }

    pub fn abs(self) -> Self {
        Self(self.0.abs())
    }

    pub const fn to_pixels(self, _rem_size: Pixels) -> Pixels {
        self
    }
}

/// Constructs a [`Pixels`] value.
pub const fn px(value: f32) -> Pixels {
    Pixels(value)
}

/// Constructs a [`Pixels`] value from rems (1 rem = 16 px).
pub const fn rems(value: f32) -> Pixels {
    Pixels(value * 16.0)
}

/// Constructs a fractional [`Length::Percent`] value (`0.5` = `50%`).
pub const fn relative(fraction: f32) -> Length {
    Length::Percent(fraction)
}

impl From<f32> for Pixels {
    fn from(v: f32) -> Self {
        Self(v)
    }
}

impl From<Pixels> for f32 {
    fn from(p: Pixels) -> Self {
        p.0
    }
}

impl Add for Pixels {
    type Output = Self;
    fn add(self, rhs: Self) -> Self {
        Self(self.0 + rhs.0)
    }
}

impl AddAssign for Pixels {
    fn add_assign(&mut self, rhs: Self) {
        self.0 += rhs.0;
    }
}

impl Sub for Pixels {
    type Output = Self;
    fn sub(self, rhs: Self) -> Self {
        Self(self.0 - rhs.0)
    }
}

impl SubAssign for Pixels {
    fn sub_assign(&mut self, rhs: Self) {
        self.0 -= rhs.0;
    }
}

impl Mul<f32> for Pixels {
    type Output = Self;
    fn mul(self, rhs: f32) -> Self {
        Self(self.0 * rhs)
    }
}

impl Div<f32> for Pixels {
    type Output = Self;
    fn div(self, rhs: f32) -> Self {
        Self(self.0 / rhs)
    }
}

impl Neg for Pixels {
    type Output = Self;
    fn neg(self) -> Self {
        Self(-self.0)
    }
}

/// CSS/Taffy dimension value.
#[derive(Debug, Copy, Clone, PartialEq, Default)]
pub enum Length {
    #[default]
    Auto,
    Px(f32),
    /// Fractional `[0.0, 1.0]` percentage (e.g., `1.0` = `100%`).
    Percent(f32),
}

impl Length {
    pub const ZERO: Self = Self::Px(0.0);
    pub const FULL: Self = Self::Percent(1.0);

    pub const fn to_pixels(self, _rem_size: Pixels) -> Pixels {
        match self {
            Self::Px(v) => Pixels(v),
            Self::Auto | Self::Percent(_) => Pixels::ZERO,
        }
    }
}

impl From<Pixels> for Length {
    fn from(p: Pixels) -> Self {
        Self::Px(p.0)
    }
}

impl From<f32> for Length {
    fn from(v: f32) -> Self {
        Self::Px(v)
    }
}

/// 2D point `(x, y)`.
#[derive(Debug, Copy, Clone, PartialEq, Default)]
pub struct Point<T = Pixels> {
    pub x: T,
    pub y: T,
}

impl<T> Point<T> {
    pub const fn new(x: T, y: T) -> Self {
        Self { x, y }
    }
}

impl Point<Pixels> {
    pub const ZERO: Self = Self::new(Pixels::ZERO, Pixels::ZERO);

    pub fn distance(self, other: Self) -> f32 {
        let dx = self.x.0 - other.x.0;
        let dy = self.y.0 - other.y.0;
        (dx * dx + dy * dy).sqrt()
    }
}

/// Constructs a `Point<Pixels>`.
pub const fn point(x: Pixels, y: Pixels) -> Point<Pixels> {
    Point::new(x, y)
}

/// 2D size `(width, height)`.
#[derive(Debug, Copy, Clone, PartialEq, Default)]
pub struct Size<T = Pixels> {
    pub width: T,
    pub height: T,
}

impl<T> Size<T> {
    pub const fn new(width: T, height: T) -> Self {
        Self { width, height }
    }
}

impl Size<Pixels> {
    pub const ZERO: Self = Self::new(Pixels::ZERO, Pixels::ZERO);
}

/// Constructs a `Size<Pixels>`.
pub const fn size(width: Pixels, height: Pixels) -> Size<Pixels> {
    Size::new(width, height)
}

/// Axis-aligned 2D rectangle defined by `origin` and `size`.
#[derive(Debug, Copy, Clone, PartialEq, Default)]
pub struct Bounds<T = Pixels> {
    pub origin: Point<T>,
    pub size: Size<T>,
}

impl<T> Bounds<T> {
    pub const fn new(origin: Point<T>, size: Size<T>) -> Self {
        Self { origin, size }
    }
}

impl Bounds<Pixels> {
    pub const ZERO: Self = Self::new(Point::ZERO, Size::ZERO);

    pub const fn from_xywh(x: f32, y: f32, width: f32, height: f32) -> Self {
        Self::new(
            Point::new(Pixels(x), Pixels(y)),
            Size::new(Pixels(width), Pixels(height)),
        )
    }

    pub const fn from_rect(rect: Rect) -> Self {
        Self::from_xywh(rect.x, rect.y, rect.width, rect.height)
    }

    pub const fn to_rect(self) -> Rect {
        Rect::new(
            self.origin.x.0,
            self.origin.y.0,
            self.size.width.0,
            self.size.height.0,
        )
    }

    pub fn left(self) -> Pixels {
        self.origin.x
    }

    pub fn top(self) -> Pixels {
        self.origin.y
    }

    pub fn right(self) -> Pixels {
        self.origin.x + self.size.width
    }

    pub fn bottom(self) -> Pixels {
        self.origin.y + self.size.height
    }

    pub fn contains(self, pt: Point<Pixels>) -> bool {
        pt.x.0 >= self.origin.x.0
            && pt.x.0 <= self.origin.x.0 + self.size.width.0
            && pt.y.0 >= self.origin.y.0
            && pt.y.0 <= self.origin.y.0 + self.size.height.0
    }

    pub fn intersect(self, other: Self) -> Self {
        let x0 = self.origin.x.0.max(other.origin.x.0);
        let y0 = self.origin.y.0.max(other.origin.y.0);
        let x1 = self.right().0.min(other.right().0);
        let y1 = self.bottom().0.min(other.bottom().0);
        Self::from_xywh(x0, y0, (x1 - x0).max(0.0), (y1 - y0).max(0.0))
    }

    pub fn is_empty(self) -> bool {
        self.size.width.0 <= 0.0 || self.size.height.0 <= 0.0
    }
}

/// Four-sided edge values (top, right, bottom, left).
#[derive(Debug, Copy, Clone, PartialEq, Default)]
pub struct Edges<T> {
    pub top: T,
    pub right: T,
    pub bottom: T,
    pub left: T,
}

impl<T: Copy> Edges<T> {
    pub const fn all(v: T) -> Self {
        Self {
            top: v,
            right: v,
            bottom: v,
            left: v,
        }
    }
}

impl Edges<Pixels> {
    pub const ZERO: Self = Self::all(Pixels::ZERO);

    pub const fn to_scene(self) -> SceneEdges {
        SceneEdges {
            top: self.top.0,
            right: self.right.0,
            bottom: self.bottom.0,
            left: self.left.0,
        }
    }
}

/// Four-corner values (top-left, top-right, bottom-right, bottom-left).
#[derive(Debug, Copy, Clone, PartialEq, Default)]
pub struct Corners<T> {
    pub top_left: T,
    pub top_right: T,
    pub bottom_right: T,
    pub bottom_left: T,
}

impl<T: Copy> Corners<T> {
    pub const fn all(v: T) -> Self {
        Self {
            top_left: v,
            top_right: v,
            bottom_right: v,
            bottom_left: v,
        }
    }
}

impl Corners<Pixels> {
    pub const ZERO: Self = Self::all(Pixels::ZERO);

    pub const fn to_scene(self) -> SceneCorners {
        SceneCorners {
            top_left: self.top_left.0,
            top_right: self.top_right.0,
            bottom_right: self.bottom_right.0,
            bottom_left: self.bottom_left.0,
        }
    }
}
