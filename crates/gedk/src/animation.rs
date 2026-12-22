//! Frame-paced declarative animation primitives (`Animation`, `AnimationElement`, `AnimationExt`)
//! and easing curves.

use std::rc::Rc;
use std::time::Duration;

use crate::app::App;
use crate::element::{AnyElement, Element, ElementId, GlobalElementId, IntoElement};
use crate::geometry::{Bounds, Pixels};
use crate::layout::LayoutId;
use crate::window::Window;

/// Easing function mapping normalized elapsed time `t in [0.0, 1.0]` to an animation delta.
pub type EasingFn = Rc<dyn Fn(f32) -> f32>;

/// Linear easing (`f(t) = t`).
pub fn linear(t: f32) -> f32 {
    t.clamp(0.0, 1.0)
}

/// Smooth quadratic ease-in-out curve.
pub fn ease_in_out(t: f32) -> f32 {
    let t = t.clamp(0.0, 1.0);
    if t < 0.5 {
        2.0 * t * t
    } else {
        1.0 - (-2.0 * t + 2.0).powi(2) * 0.5
    }
}

/// Fast-start quintic ease-out curve.
pub fn ease_out_quint(t: f32) -> f32 {
    let t = t.clamp(0.0, 1.0);
    1.0 - (1.0 - t).powi(5)
}

/// Cubic ease-in-out curve.
pub fn ease_in_out_cubic(t: f32) -> f32 {
    let t = t.clamp(0.0, 1.0);
    if t < 0.5 {
        4.0 * t * t * t
    } else {
        1.0 - (-2.0 * t + 2.0).powi(3) * 0.5
    }
}

/// Quadratic ease-in curve (`t^2`).
pub fn quadratic(t: f32) -> f32 {
    let t = t.clamp(0.0, 1.0);
    t * t
}

/// Composes `easing` into a symmetric bounce (0 -> 1 -> 0 over `t in [0, 1]`).
pub fn bounce(easing: impl Fn(f32) -> f32 + 'static) -> impl Fn(f32) -> f32 {
    move |t: f32| {
        let t = t.clamp(0.0, 1.0);
        if t < 0.5 {
            easing(t * 2.0)
        } else {
            easing((1.0 - t) * 2.0)
        }
    }
}

/// Produces a smooth sinusoidal pulsation oscillating between `min` and `max`.
pub fn pulsating_between(min: f32, max: f32) -> impl Fn(f32) -> f32 {
    move |t: f32| {
        let wave = 0.5 - 0.5 * (t.clamp(0.0, 1.0) * std::f32::consts::TAU).cos();
        min + (max - min) * wave
    }
}

/// Declarative timing and easing specification for an element animation.
#[derive(Clone)]
pub struct Animation {
    pub duration: Duration,
    pub oneshot: bool,
    pub easing: EasingFn,
    /// When `true` (default), animations snap directly to their settled end state if the OS
    /// reports `prefers_reduced_motion`. Call [`Self::ignore_reduced_motion`] for essential
    /// animations that must run regardless.
    pub respect_reduced_motion: bool,
}

impl Animation {
    /// Creates a one-shot animation lasting `duration` with [`linear`] easing.
    pub fn new(duration: Duration) -> Self {
        Self {
            duration,
            oneshot: true,
            easing: Rc::new(linear),
            respect_reduced_motion: true,
        }
    }

    /// Makes the animation repeat indefinitely.
    pub fn repeat(mut self) -> Self {
        self.oneshot = false;
        self
    }

    /// Sets a custom easing function on this animation.
    pub fn with_easing(mut self, easing: impl Fn(f32) -> f32 + 'static) -> Self {
        self.easing = Rc::new(easing);
        self
    }

    /// Opts out of automatic reduced-motion snapping for essential motion.
    pub fn ignore_reduced_motion(mut self) -> Self {
        self.respect_reduced_motion = false;
        self
    }

    /// Evaluates `(delta, is_complete)` at `elapsed` time since the animation started.
    pub fn evaluate(&self, elapsed: Duration) -> (f32, bool) {
        let dur = self.duration.as_secs_f32();
        if dur <= 1e-6 {
            return ((self.easing)(1.0), self.oneshot);
        }
        let raw = elapsed.as_secs_f32() / dur;
        if self.oneshot {
            if raw >= 1.0 {
                ((self.easing)(1.0), true)
            } else {
                ((self.easing)(raw.clamp(0.0, 1.0)), false)
            }
        } else {
            ((self.easing)(raw.fract()), false)
        }
    }
}

/// Extension trait attaching frame-paced animations to any [`IntoElement`].
pub trait AnimationExt: Sized {
    /// Animates this element across frames using a single [`Animation`].
    fn with_animation<E: IntoElement + 'static>(
        self,
        id: impl Into<ElementId>,
        animation: Animation,
        animator: impl Fn(Self, f32) -> E + 'static,
    ) -> AnimationElement<Self>
    where
        Self: 'static,
    {
        AnimationElement {
            id: id.into(),
            element: Some(self),
            animations: vec![animation],
            animator: Box::new(move |el, delta| animator(el, delta).into_any_element()),
        }
    }

    /// Animates this element across a sequence of chained [`Animation`] stages.
    fn with_animations<E: IntoElement + 'static>(
        self,
        id: impl Into<ElementId>,
        animations: Vec<Animation>,
        animator: impl Fn(Self, usize, f32) -> E + 'static,
    ) -> ChainedAnimationElement<Self>
    where
        Self: 'static,
    {
        ChainedAnimationElement {
            id: id.into(),
            element: Some(self),
            animations,
            animator: Box::new(move |el, stage, delta| {
                animator(el, stage, delta).into_any_element()
            }),
        }
    }
}

impl<T: IntoElement> AnimationExt for T {}

/// Wrapper element driving a single [`Animation`] off [`Window`]'s frame clock.
pub struct AnimationElement<E: 'static> {
    id: ElementId,
    element: Option<E>,
    animations: Vec<Animation>,
    animator: Box<dyn Fn(E, f32) -> AnyElement>,
}

impl<E: 'static> Element for AnimationElement<E> {
    type RequestLayoutState = AnyElement;
    type PrepaintState = ();

    fn id(&self) -> Option<ElementId> {
        Some(self.id.clone())
    }

    fn request_layout(
        &mut self,
        id: Option<&GlobalElementId>,
        window: &mut Window,
        cx: &mut App,
    ) -> (LayoutId, Self::RequestLayoutState) {
        let key = id.map(GlobalElementId::stable_hash).unwrap_or(0);
        let anim = self
            .animations
            .first()
            .cloned()
            .unwrap_or_else(|| Animation::new(Duration::ZERO));
        let (delta, done) = if anim.respect_reduced_motion && window.prefers_reduced_motion() {
            ((anim.easing)(1.0), true)
        } else {
            let elapsed = window.animation_elapsed(key);
            anim.evaluate(elapsed)
        };
        if !done {
            window.request_animation_frame();
        }
        let el = self
            .element
            .take()
            .expect("AnimationElement::request_layout called once");
        let mut built = (self.animator)(el, delta);
        let layout_id = built.request_layout(window, cx);
        (layout_id, built)
    }

    fn prepaint(
        &mut self,
        _id: Option<&GlobalElementId>,
        bounds: Bounds<Pixels>,
        child: &mut Self::RequestLayoutState,
        window: &mut Window,
        cx: &mut App,
    ) {
        child.prepaint_with_origin(bounds.origin, window, cx);
    }

    fn paint(
        &mut self,
        _id: Option<&GlobalElementId>,
        _bounds: Bounds<Pixels>,
        child: &mut Self::RequestLayoutState,
        _prepaint: &mut Self::PrepaintState,
        window: &mut Window,
        cx: &mut App,
    ) {
        child.paint(window, cx);
    }
}

/// Wrapper element driving a multi-stage sequence of [`Animation`]s.
pub struct ChainedAnimationElement<E: 'static> {
    id: ElementId,
    element: Option<E>,
    animations: Vec<Animation>,
    animator: Box<dyn Fn(E, usize, f32) -> AnyElement>,
}

impl<E: 'static> Element for ChainedAnimationElement<E> {
    type RequestLayoutState = AnyElement;
    type PrepaintState = ();

    fn id(&self) -> Option<ElementId> {
        Some(self.id.clone())
    }

    fn request_layout(
        &mut self,
        id: Option<&GlobalElementId>,
        window: &mut Window,
        cx: &mut App,
    ) -> (LayoutId, Self::RequestLayoutState) {
        let key = id.map(GlobalElementId::stable_hash).unwrap_or(0);
        let reduced = window.prefers_reduced_motion()
            && self.animations.iter().all(|a| a.respect_reduced_motion);
        let (stage, delta, done) = if reduced && !self.animations.is_empty() {
            let last_idx = self.animations.len() - 1;
            let last_delta = (self.animations[last_idx].easing)(1.0);
            (last_idx, last_delta, true)
        } else {
            let mut remaining = window.animation_elapsed(key);
            let mut stage = 0usize;
            let mut delta = 1.0_f32;
            let mut done = true;
            for (idx, anim) in self.animations.iter().enumerate() {
                stage = idx;
                let (d, stage_done) = anim.evaluate(remaining);
                delta = d;
                if !stage_done {
                    done = false;
                    break;
                }
                remaining = remaining.saturating_sub(anim.duration);
            }
            (stage, delta, done)
        };
        if !done {
            window.request_animation_frame();
        }
        let el = self
            .element
            .take()
            .expect("ChainedAnimationElement::request_layout called once");
        let mut built = (self.animator)(el, stage, delta);
        let layout_id = built.request_layout(window, cx);
        (layout_id, built)
    }

    fn prepaint(
        &mut self,
        _id: Option<&GlobalElementId>,
        bounds: Bounds<Pixels>,
        child: &mut Self::RequestLayoutState,
        window: &mut Window,
        cx: &mut App,
    ) {
        child.prepaint_with_origin(bounds.origin, window, cx);
    }

    fn paint(
        &mut self,
        _id: Option<&GlobalElementId>,
        _bounds: Bounds<Pixels>,
        child: &mut Self::RequestLayoutState,
        _prepaint: &mut Self::PrepaintState,
        window: &mut Window,
        cx: &mut App,
    ) {
        child.paint(window, cx);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn easings_and_animation_evaluation_progress_smoothly() {
        assert!((linear(0.0) - 0.0).abs() < 1e-6);
        assert!((linear(0.5) - 0.5).abs() < 1e-6);
        assert!((ease_in_out(0.5) - 0.5).abs() < 1e-6);
        assert!(ease_out_quint(0.5) > 0.9);
        let pulse = pulsating_between(0.2, 0.8);
        assert!((pulse(0.0) - 0.2).abs() < 1e-5);
        assert!((pulse(0.5) - 0.8).abs() < 1e-5);

        let anim = Animation::new(Duration::from_millis(200)).with_easing(ease_in_out);
        let (d0, done0) = anim.evaluate(Duration::from_millis(100));
        assert!(!done0);
        assert!((d0 - 0.5).abs() < 1e-5);
        let (d1, done1) = anim.evaluate(Duration::from_millis(250));
        assert!(done1);
        assert!((d1 - 1.0).abs() < 1e-5);

        let looping = Animation::new(Duration::from_millis(100)).repeat();
        let (dl, done_l) = looping.evaluate(Duration::from_millis(250));
        assert!(!done_l);
        assert!((dl - 0.5).abs() < 1e-4);
    }

    #[test]
    fn animation_and_spring_snap_under_reduced_motion() {
        use crate::elements::div;
        use crate::geometry::{Size, px};
        use crate::spring::{Spring, SpringPhysics};
        use crate::style::Styled;
        use gedk_platform::{AccessibilityPreferences, Appearance, WindowId};
        use std::cell::Cell;

        let mut app = App::new();
        let mut win = Window::new(WindowId::PRIMARY, Size::new(px(200.0), px(100.0)), 1.0);
        win.set_os_preferences(
            Appearance::Dark,
            AccessibilityPreferences {
                reduce_motion: Some(true),
                ..Default::default()
            },
        );
        let observed = Rc::new(Cell::new(0.0f32));
        let obs_c = Rc::clone(&observed);
        let el = div()
            .w(px(40.0))
            .h(px(40.0))
            .with_animation(
                "fade",
                Animation::new(Duration::from_secs(10)),
                move |d, delta| {
                    obs_c.set(delta);
                    d.opacity(delta)
                },
            )
            .into_any_element();
        win.draw_element(el, &mut app);
        assert!((observed.get() - 1.0).abs() < 1e-4);
        assert!(!win.has_pending_animation_frame());

        let mut spring = Spring::new(0.0, SpringPhysics::gentle());
        spring.set_target(100.0);
        let val = spring.step_for_window(Duration::from_millis(16), &win);
        assert!((val - 100.0).abs() < 1e-4);
        assert!(spring.is_settled());
    }
}
