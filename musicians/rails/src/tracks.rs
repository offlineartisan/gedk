//! Equal tracks, e.g. a bank of channel strips or subdivision pads. Measure
//! in logical pixels once, then share the same edges for layout and input.

#[derive(Clone, Copy, Debug)]
pub struct Tracks {
    origin: f32,
    pitch: f32,
    gap: f32,
    count: usize,
}

impl Tracks {
    /// Like repeat(count, minmax(min, 1fr)). Let the caller choose a compact
    /// layout when this cannot fit. Reserve space for internal gutters only.
    pub fn fit(origin: f32, extent: f32, count: usize, gap: f32, min: f32) -> Option<Self> {
        if count == 0
            || ![origin, extent, gap, min].iter().all(|v| v.is_finite())
            || gap < 0.
            || min < 1.
            || extent <= 0.
        {
            return None;
        }
        let gap = gap.round();
        let pitch = (extent.round() + gap) / count as f32;
        (pitch.floor() - gap >= min).then_some(Self {
            origin: origin.round(),
            pitch,
            gap,
            count,
        })
    }
    /// Rounded cumulative boundaries distribute spare pixels without drift.
    pub fn span(&self, index: usize) -> Option<(f32, f32)> {
        if index >= self.count {
            return None;
        }
        let edge = |i: usize| self.origin + (i as f32 * self.pitch).round();
        let start = edge(index);
        Some((start, edge(index + 1) - start - self.gap))
    }
    pub fn hit(&self, coordinate: f32) -> Option<usize> {
        (0..self.count).find(|&i| {
            let (start, size) = self.span(i).unwrap();
            (start..start + size).contains(&coordinate)
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn rounded_boundaries_share_hit_geometry() {
        for count in 3..=12 {
            for width in 320..=341 {
                let tracks = Tracks::fit(7., width as f32, count, 2., 24.).unwrap();
                let mut edge = 7.;
                for i in 0..count {
                    let (x, w) = tracks.span(i).unwrap();
                    assert_eq!(x, edge);
                    assert!(w >= 24.);
                    assert_eq!(tracks.hit(x), Some(i));
                    assert_eq!(tracks.hit(x + w - 0.1), Some(i));
                    assert_eq!(tracks.hit(x + w), None);
                    edge = x + w + 2.;
                }
                assert_eq!(edge - 2., 7. + width as f32);
                assert_eq!(tracks.span(count), None);
            }
        }
    }
    #[test]
    fn compact_mode_is_a_choice() {
        assert!(Tracks::fit(0., 24., 0, 0., 24.).is_none());
        assert!(Tracks::fit(0., 100., 4, 2., 24.).is_none());
        assert!(Tracks::fit(0., 102., 4, 2., 24.).is_some());
    }
}
