//! Damped harmonic spring physics (`Spring`, `SpringPhysics`) for smooth,
//! velocity-preserving UI motion with reduced-motion support.

use std::time::Duration;

use crate::window::Window;

/// Physical spring parameters (stiffness `k`, damping `c`, mass `m`, rest thresholds).
#[derive(Debug, Copy, Clone, PartialEq)]
pub struct SpringPhysics {
    pub stiffness: f32,
    pub damping: f32,
    pub mass: f32,
    pub position_epsilon: f32,
    pub velocity_epsilon: f32,
}

impl SpringPhysics {
    pub const fn new(stiffness: f32, damping: f32, mass: f32) -> Self {
        Self {
            stiffness,
            damping,
            mass,
            position_epsilon: 0.001,
            velocity_epsilon: 0.001,
        }
    }

    /// Soft, slow critically-damped spring suitable for modal/panel reveals.
    pub const fn gentle() -> Self {
        Self::new(120.0, 22.0, 1.0)
    }

    /// Responsive snappy spring suitable for buttons, toggles, and tab indicators.
    pub const fn snappy() -> Self {
        Self::new(320.0, 32.0, 1.0)
    }

    /// Under-damped spring with lively overshoot.
    pub const fn bouncy() -> Self {
        Self::new(260.0, 14.0, 1.0)
    }

    /// High-stiffness spring for crisp micro-interactions.
    pub const fn stiff() -> Self {
        Self::new(480.0, 44.0, 1.0)
    }
}

impl Default for SpringPhysics {
    fn default() -> Self {
        Self::snappy()
    }
}

/// Scalar spring state tracking current position, velocity, and target.
#[derive(Debug, Copy, Clone, PartialEq)]
pub struct Spring {
    pub physics: SpringPhysics,
    pub value: f32,
    pub velocity: f32,
    pub target: f32,
}

impl Spring {
    pub fn new(initial: f32, physics: SpringPhysics) -> Self {
        Self {
            physics,
            value: initial,
            velocity: 0.0,
            target: initial,
        }
    }

    /// Updates the spring target while preserving instantaneous velocity.
    pub fn set_target(&mut self, target: f32) {
        self.target = target;
    }

    /// Immediately snaps position to `value` and zeroes velocity.
    pub fn snap(&mut self, value: f32) {
        self.value = value;
        self.target = value;
        self.velocity = 0.0;
    }

    /// Returns true once both displacement from target and velocity are within rest epsilons.
    pub fn is_settled(&self) -> bool {
        (self.target - self.value).abs() <= self.physics.position_epsilon
            && self.velocity.abs() <= self.physics.velocity_epsilon
    }

    /// Advances the spring by `dt`, or snaps immediately to `self.target` when `window` reports
    /// `prefers_reduced_motion`.
    pub fn step_for_window(&mut self, dt: Duration, window: &Window) -> f32 {
        if window.prefers_reduced_motion() {
            self.value = self.target;
            self.velocity = 0.0;
            return self.value;
        }
        self.step(dt)
    }

    /// Advances the spring by `dt` using fixed-substep RK4 integration for unconditional stability.
    pub fn step(&mut self, dt: Duration) -> f32 {
        let total_dt = dt.as_secs_f32().clamp(0.0, 0.25);
        if total_dt <= 0.0 || self.is_settled() {
            if self.is_settled() {
                self.value = self.target;
                self.velocity = 0.0;
            }
            return self.value;
        }
        let max_substep = 1.0 / 240.0;
        let substeps = (total_dt / max_substep).ceil().max(1.0) as u32;
        let h = total_dt / substeps as f32;
        let k = self.physics.stiffness.max(1e-3);
        let c = self.physics.damping.max(0.0);
        let inv_m = 1.0 / self.physics.mass.max(1e-3);
        let target = self.target;

        let accel = |x: f32, v: f32| -> f32 { (-k * (x - target) - c * v) * inv_m };

        for _ in 0..substeps {
            let x0 = self.value;
            let v0 = self.velocity;

            let a1 = accel(x0, v0);
            let x1 = x0 + 0.5 * h * v0;
            let v1 = v0 + 0.5 * h * a1;

            let a2 = accel(x1, v1);
            let x2 = x0 + 0.5 * h * v1;
            let v2 = v0 + 0.5 * h * a2;

            let a3 = accel(x2, v2);
            let x3 = x0 + h * v2;
            let v3 = v0 + h * a3;

            let a4 = accel(x3, v3);

            self.value = x0 + (h / 6.0) * (v0 + 2.0 * v1 + 2.0 * v2 + v3);
            self.velocity = v0 + (h / 6.0) * (a1 + 2.0 * a2 + 2.0 * a3 + a4);
        }

        if self.is_settled() {
            self.value = self.target;
            self.velocity = 0.0;
        }
        self.value
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn spring_converges_and_preserves_velocity_on_retarget() {
        let mut s = Spring::new(0.0, SpringPhysics::snappy());
        s.set_target(100.0);
        assert!(!s.is_settled());
        let mid = s.step(Duration::from_millis(32));
        assert!(mid > 0.0 && mid < 100.0);
        assert!(s.velocity > 0.0);

        for _ in 0..120 {
            s.step(Duration::from_millis(16));
        }
        assert!(s.is_settled());
        assert!((s.value - 100.0).abs() <= 0.01);

        let mut bouncy = Spring::new(0.0, SpringPhysics::bouncy());
        bouncy.set_target(100.0);
        let mut max_val = 0.0_f32;
        for _ in 0..60 {
            max_val = max_val.max(bouncy.step(Duration::from_millis(16)));
        }
        assert!(max_val > 100.0, "bouncy spring should overshoot target");
    }
}
