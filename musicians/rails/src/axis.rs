//! One bounded mapping for native drawing, dragging and inverse hit testing.
#[derive(Clone, Copy, Debug)]
pub struct Axis {
    values: [f32; 2],
    pixels: [f32; 2],
}

impl Axis {
    /// Each pair can be descending, for example gain on a vertical fader.
    pub fn new(values: [f32; 2], pixels: [f32; 2]) -> Option<Self> {
        let valid = |[a, b]: [f32; 2]| a != b && (a - b).is_finite();
        (valid(values) && valid(pixels)).then_some(Self { values, pixels })
    }

    fn map(x: f32, [a, b]: [f32; 2], [c, d]: [f32; 2]) -> f32 {
        c + (d - c) * ((x - a) / (b - a)).clamp(0., 1.)
    }

    pub fn position(self, value: f32) -> f32 {
        Self::map(value, self.values, self.pixels)
    }

    pub fn value(self, position: f32) -> f32 {
        Self::map(position, self.pixels, self.values)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn inverse_survives_resize_and_off_track_drags() {
        for height in [200., 342., 567.5] {
            let gain = Axis::new([6., -36.], [20., height - 20.]).unwrap();
            assert_eq!(gain.value(-40.), 6.);
            assert_eq!(gain.value(height + 40.), -36.);
            for db in -36..=6 {
                let y = gain.position(db as f32);
                assert_eq!(gain.value(y.round()).round(), db as f32);
            }
        }
        assert!(Axis::new([0., 1.], [1., 1.]).is_none());
        assert!(Axis::new([f32::NAN, 1.], [1., 2.]).is_none());
    }
}
