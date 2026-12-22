//! Small deterministic building blocks for native layout, motion and design rehearsals.
mod axis;
pub mod ergonomics;
mod tracks;
pub use axis::Axis;
pub use tracks::Tracks;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Spec {
    pub id: u32,
    pub width: u32,
    pub height: u32,
    pub tempo: u16,
    pub bars: u8,
    pub tracks: u8,
    pub reduced: bool,
    pub variant: u8,
    pub revision: u8,
    pub time_ms: Option<u32>,
}

impl Default for Spec {
    fn default() -> Self {
        Self {
            id: 0,
            width: 1280,
            height: 720,
            tempo: 112,
            bars: 8,
            tracks: 4,
            reduced: false,
            variant: 0,
            revision: 1,
            time_ms: None,
        }
    }
}

pub fn ease_out(t: f32) -> f32 {
    1. - (1. - t.clamp(0., 1.)).powi(3)
}

pub fn cue(ms: u32, start: u32, duration: u32, reduced: bool) -> f32 {
    if ms < start {
        0.
    } else if reduced || duration == 0 {
        1.
    } else {
        ease_out((ms - start) as f32 / duration as f32)
    }
}

/// Short, bounded interaction timing. Audio transport stays on the sample clock.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Motion {
    Press,
    Enter,
    Exit,
    Change,
}
impl Motion {
    /// Defaults for a precision desktop instrument, in milliseconds.
    pub fn duration(self, travel_px: f32, reduced: bool) -> u32 {
        if reduced {
            return 0;
        }
        let base = match self {
            Self::Press => return 72,
            Self::Enter => 172.,
            Self::Exit => 122.,
            Self::Change => 138.,
        };
        let distance = travel_px.abs().clamp(24., 480.);
        (base * (distance / 100.).powf(0.25)).round().min(280.) as u32
    }
}

/// A cubic timing curve with CSS-compatible time coordinates.
/// Use a curve as an easing closure with gedk's Animation::with_easing.
#[derive(Clone, Copy, Debug)]
pub struct Curve([f32; 4]);

impl Curve {
    pub const SETTLE: Self = Self([0.2, 0.78, 0.22, 1.]);
    pub fn new(x1: f32, y1: f32, x2: f32, y2: f32) -> Option<Self> {
        let handles = [x1, y1, x2, y2];
        (handles.iter().all(|v| v.is_finite())
            && (0.0..=1.).contains(&x1)
            && (0.0..=1.).contains(&x2))
        .then_some(Self(handles))
    }
    pub fn sample(self, t: f32) -> f32 {
        let [x1, y1, x2, y2] = self.0;
        if t <= 0. {
            return 0.;
        }
        if t >= 1. {
            return 1.;
        }
        let cubic = |a: f32, b: f32, u: f32| {
            3. * (1. - u) * (1. - u) * u * a + 3. * (1. - u) * u * u * b + u * u * u
        };
        // Invert the horizontal coordinate. Plugging time directly into the
        // vertical polynomial gives the wrong velocity for asymmetric handles.
        let (mut low, mut high) = (0., 1.);
        for _ in 0..20 {
            let mid = (low + high) * 0.5;
            if cubic(x1, x2, mid) < t {
                low = mid
            } else {
                high = mid
            }
        }
        cubic(y1, y2, (low + high) * 0.5)
    }
}

#[derive(Clone, Copy, Debug)]
pub struct Transition {
    start: u32,
    duration: u32,
    from: f32,
    to: f32,
}
impl Transition {
    pub fn still(value: f32) -> Self {
        Self {
            start: 0,
            duration: 0,
            from: value,
            to: value,
        }
    }
    pub fn value(self, ms: u32) -> f32 {
        if ms < self.start {
            return self.from;
        }
        if !self.active(ms) {
            return self.to;
        }
        self.from
            + (self.to - self.from)
                * Curve::SETTLE.sample((ms - self.start) as f32 / self.duration as f32)
    }
    pub fn active(self, ms: u32) -> bool {
        ms >= self.start && ms - self.start < self.duration
    }
    /// Begin at the displayed value, even if another control interrupts the move.
    pub fn retarget(&mut self, ms: u32, to: f32, kind: Motion, reduced: bool) {
        let duration = kind.duration(to - self.value(ms), reduced);
        self.retarget_over(ms, to, duration);
    }

    /// Use when the property has a separate display scale, such as decibels.
    pub fn retarget_over(&mut self, ms: u32, to: f32, duration: u32) {
        let from = self.value(ms);
        *self = Self {
            start: ms,
            duration: if from == to { 0 } else { duration },
            from,
            to,
        };
    }
}

/// Place each visual cue relative to a meaningful event, independent of frame rate.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Beat {
    pub start: u32,
    pub duration: u32,
}
impl Beat {
    pub const fn new(start: u32, duration: u32) -> Self {
        Self { start, duration }
    }
    pub fn end(self) -> u32 {
        self.start.saturating_add(self.duration)
    }
    /// Negative offsets overlap the preceding cue.
    pub fn then(self, offset: i32, duration: u32) -> Self {
        Self::new(self.end().saturating_add_signed(offset), duration)
    }
    /// Distribute the group through a single time budget. The end never drifts as count grows.
    pub fn stagger(self, index: u32, count: u32, spread: u32) -> Self {
        let last = count.saturating_sub(1);
        let delay =
            (u64::from(index.min(last)) * u64::from(spread) / u64::from(last.max(1))) as u32;
        Self::new(self.start.saturating_add(delay), self.duration)
    }
    pub fn at(self, ms: u32, reduced: bool) -> f32 {
        cue(ms, self.start, self.duration, reduced)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn reverse_midway_and_snap() {
        let mut x = Transition::still(0.);
        x.retarget(10, 124., Motion::Enter, false);
        let mid = x.value(60);
        assert!(x.active(60) && mid > 0. && mid < 124.);
        x.retarget(60, 0., Motion::Exit, false);
        assert_eq!(x.value(60), mid);
        x.retarget(65, 231., Motion::Change, true);
        assert_eq!(x.value(65), 231.);
        assert!(!x.active(65));
    }
    #[test]
    fn labels_are_frame_rate_independent() {
        let start = Beat::new(200, 160);
        let end = start.then(-40, 150);
        assert_eq!(end.start, 320);
        assert_eq!(end.at(319, true), 0.);
        assert_eq!(end.at(320, true), 1.);
        assert_eq!(start.stagger(127, 128, 400).end(), 760);
        assert_eq!(start.stagger(0, 1, 400), start);
        assert!(start.at(250, false) > 0. && start.at(250, false) < 1.);
    }
    #[test]
    fn handle_inversion_and_timing_bounds() {
        assert!(Curve::new(1.01, 0., 0., 1.).is_none());
        let straight = Curve::new(0., 0., 0.5, 0.5).unwrap();
        for i in 0..1001 {
            let t = i as f32 / 1000.;
            assert!((straight.sample(t) - t).abs() < 0.00001);
            assert!((0.0..=1.).contains(&Curve::SETTLE.sample(t)));
        }
        for x in [0., 10., 50., 100., 300., 2000.] {
            assert!(Motion::Enter.duration(x, false) < 300);
            assert!(Motion::Enter.duration(x, false) > Motion::Exit.duration(x, false));
            assert_eq!(Motion::Enter.duration(x, true), 0);
        }
    }
}
