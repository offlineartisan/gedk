//! RGBA and HSLA color types and constructors.

/// Straight-alpha sRGBA color with channels in `[0.0, 1.0]`.
#[derive(Debug, Copy, Clone, PartialEq, Default)]
pub struct Rgba {
    pub r: f32,
    pub g: f32,
    pub b: f32,
    pub a: f32,
}

impl Rgba {
    pub const fn new(r: f32, g: f32, b: f32, a: f32) -> Self {
        Self { r, g, b, a }
    }

    pub const fn to_array(self) -> [f32; 4] {
        [self.r, self.g, self.b, self.a]
    }

    pub fn opacity(mut self, alpha: f32) -> Self {
        self.a = (self.a * alpha).clamp(0.0, 1.0);
        self
    }

    pub fn to_hsla(self) -> Hsla {
        let max = self.r.max(self.g).max(self.b);
        let min = self.r.min(self.g).min(self.b);
        let l = (max + min) * 0.5;
        let d = max - min;
        if d.abs() < 1e-6 {
            return Hsla {
                h: 0.0,
                s: 0.0,
                l,
                a: self.a,
            };
        }
        let s = if l > 0.5 {
            d / (2.0 - max - min)
        } else {
            d / (max + min)
        };
        let mut h = if (max - self.r).abs() < 1e-6 {
            (self.g - self.b) / d + if self.g < self.b { 6.0 } else { 0.0 }
        } else if (max - self.g).abs() < 1e-6 {
            (self.b - self.r) / d + 2.0
        } else {
            (self.r - self.g) / d + 4.0
        };
        h /= 6.0;
        Hsla { h, s, l, a: self.a }
    }
}

/// HSLA color with `h`, `s`, `l`, `a` in `[0.0, 1.0]`.
#[derive(Debug, Copy, Clone, PartialEq, Default)]
pub struct Hsla {
    pub h: f32,
    pub s: f32,
    pub l: f32,
    pub a: f32,
}

impl Hsla {
    pub const fn new(h: f32, s: f32, l: f32, a: f32) -> Self {
        Self { h, s, l, a }
    }

    pub fn opacity(mut self, alpha: f32) -> Self {
        self.a = (self.a * alpha).clamp(0.0, 1.0);
        self
    }

    pub fn to_rgba(self) -> Rgba {
        let h = self.h.rem_euclid(1.0);
        let s = self.s.clamp(0.0, 1.0);
        let l = self.l.clamp(0.0, 1.0);
        if s <= 1e-6 {
            return Rgba::new(l, l, l, self.a);
        }
        let q = if l < 0.5 {
            l * (1.0 + s)
        } else {
            l + s - l * s
        };
        let p = 2.0 * l - q;
        let hue_to_rgb = |mut t: f32| -> f32 {
            if t < 0.0 {
                t += 1.0;
            }
            if t > 1.0 {
                t -= 1.0;
            }
            if t < 1.0 / 6.0 {
                return p + (q - p) * 6.0 * t;
            }
            if t < 0.5 {
                return q;
            }
            if t < 2.0 / 3.0 {
                return p + (q - p) * (2.0 / 3.0 - t) * 6.0;
            }
            p
        };
        Rgba::new(
            hue_to_rgb(h + 1.0 / 3.0),
            hue_to_rgb(h),
            hue_to_rgb(h - 1.0 / 3.0),
            self.a,
        )
    }
}

impl From<Hsla> for Rgba {
    fn from(c: Hsla) -> Self {
        c.to_rgba()
    }
}

impl From<Rgba> for Hsla {
    fn from(c: Rgba) -> Self {
        c.to_hsla()
    }
}

impl From<[f32; 4]> for Rgba {
    fn from([r, g, b, a]: [f32; 4]) -> Self {
        Self::new(r, g, b, a)
    }
}

/// Constructs an opaque [`Rgba`] color from `0xRRGGBB`.
pub fn rgb(hex: u32) -> Rgba {
    let r = ((hex >> 16) & 0xFF) as f32 / 255.0;
    let g = ((hex >> 8) & 0xFF) as f32 / 255.0;
    let b = (hex & 0xFF) as f32 / 255.0;
    Rgba::new(r, g, b, 1.0)
}

/// Constructs an [`Rgba`] color from `0xRRGGBBAA`.
pub fn rgba(hex: u32) -> Rgba {
    let r = ((hex >> 24) & 0xFF) as f32 / 255.0;
    let g = ((hex >> 16) & 0xFF) as f32 / 255.0;
    let b = ((hex >> 8) & 0xFF) as f32 / 255.0;
    let a = (hex & 0xFF) as f32 / 255.0;
    Rgba::new(r, g, b, a)
}

/// Constructs an [`Hsla`] color.
pub const fn hsla(h: f32, s: f32, l: f32, a: f32) -> Hsla {
    Hsla::new(h, s, l, a)
}

pub const fn black() -> Rgba {
    Rgba::new(0.0, 0.0, 0.0, 1.0)
}

pub const fn white() -> Rgba {
    Rgba::new(1.0, 1.0, 1.0, 1.0)
}

pub const fn transparent_black() -> Rgba {
    Rgba::new(0.0, 0.0, 0.0, 0.0)
}

pub const fn opaque_grey(lightness: f32, alpha: f32) -> Rgba {
    Rgba::new(lightness, lightness, lightness, alpha)
}
