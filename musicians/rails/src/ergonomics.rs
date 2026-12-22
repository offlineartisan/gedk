//! Small measurements for comparing native layouts with the same task.
//! Logical pixels keep these independent of device pixel density.

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Target {
    pub x: f32,
    pub y: f32,
    pub width: f32,
    pub height: f32,
}
impl Target {
    pub fn center(self) -> (f32, f32) {
        (self.x + self.width * 0.5, self.y + self.height * 0.5)
    }
    /// Land close to one edge but outside the rounded corners.
    pub fn off_center(self, side: usize) -> (f32, f32) {
        let (cx, cy) = self.center();
        let d = 4_f32.min(0.25 * self.width.min(self.height));
        match side % 4 {
            0 => (self.x + d, cy),
            1 => (cx, self.y + d),
            2 => (self.x + self.width - d, cy),
            _ => (cx, self.y + self.height - d),
        }
    }
    /// Separation between nearest edges, zero for touching or intersecting boxes.
    pub fn gap(self, other: Self) -> f32 {
        let dx = (self.x - other.x - other.width)
            .max(other.x - self.x - self.width)
            .max(0.);
        let dy = (self.y - other.y - other.height)
            .max(other.y - self.y - self.height)
            .max(0.);
        dx.hypot(dy)
    }
    pub fn travel_from(self, last: Self) -> f32 {
        let (x, y) = self.center();
        let (a, b) = last.center();
        (x - a).hypot(y - b)
    }
}

/// Keep the identifying suffix of a long export path in a monospace readout.
/// Counts Unicode scalar values. Allow room for wide glyphs in the caller.
pub fn fit_tail(text: &str, limit: usize) -> String {
    if limit == 0 {
        return String::new();
    }
    let skip = text.chars().count().saturating_sub(limit);
    if skip == 0 {
        return text.to_owned();
    }
    std::iter::once('…')
        .chain(text.chars().skip(skip + 1))
        .collect()
}

/// Relative luminance contrast for opaque 0xRRGGBB token pairs.
/// Inspect the final pixels as well for translucency, texture and fine lines.
pub fn contrast(ink: u32, surface: u32) -> f32 {
    let luminance = |color: u32| {
        let channel = |shift: u32| {
            let v = ((color >> shift) & 255) as f32 / 255.;
            if v <= 0.04045 {
                v / 12.92
            } else {
                ((v + 0.055) / 1.055).powf(2.4)
            }
        };
        0.2126 * channel(16) + 0.7152 * channel(8) + 0.0722 * channel(0)
    };
    let a = luminance(ink);
    let b = luminance(surface);
    (a.max(b) + 0.05) / (a.min(b) + 0.05)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn preserve_the_filename_on_narrow_displays() {
        assert_eq!(fit_tail("écho.wav", 8), "écho.wav");
        assert_eq!(fit_tail("/takes/écho.wav", 9), "…écho.wav");
        assert_eq!(fit_tail("music", 1), "…");
        assert_eq!(fit_tail("music", 0), "");
    }
    #[test]
    fn use_edges_for_clearance_and_centers_for_travel() {
        let a = Target {
            x: 10.,
            y: 0.,
            width: 48.,
            height: 40.,
        };
        let b = Target {
            x: 61.,
            y: 44.,
            ..a
        };
        assert_eq!(a.gap(b), 5.);
        assert_eq!(a.gap(a), 0.);
        assert_eq!(a.gap(b), b.gap(a));
        assert_eq!(a.off_center(2), (54., 20.));
        assert_eq!(a.off_center(3), (34., 36.));
        assert_eq!(a.travel_from(b), 51f32.hypot(44.));
    }
    #[test]
    fn opaque_token_pairs_are_symmetric() {
        assert!((contrast(0, 0xffffff) - 21.).abs() < 0.00001);
        assert_eq!(contrast(0xdddddd, 0xdddddd), 1.);
        assert_eq!(contrast(0x123456, 0xffffff), contrast(0xffffff, 0x123456));
        assert!(contrast(0x767676, 0xffffff) > 4.5);
        assert!(contrast(0x777777, 0xffffff) < 4.5);
    }
}
