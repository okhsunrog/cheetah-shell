//! Motion and theme resources shared by the shell and its Slint applications.
use std::time::Duration;

pub const SHEET_DURATION: Duration = Duration::from_millis(220);
pub const LAUNCH_EXPAND: Duration = Duration::from_millis(210);
pub const LAUNCH_FADE: Duration = Duration::from_millis(115);

/// Fraction of the distance remaining during a sheet settle.
pub fn sheet_remaining(t: f64) -> f64 {
    (1. - t.clamp(0., 1.)).powi(3)
}

#[derive(Default)]
pub struct Spring {
    pub target: f64,
    pub velocity: f64,
}

impl Spring {
    // Exact critically damped step. Finger velocity is in axis units per second.
    pub fn step(&mut self, value: &mut f64, dt: f64) -> bool {
        self.step_with_rate(value,dt,22.)
    }
    /// Exact step for a positive angular frequency in radians per second.
    pub fn step_with_rate(&mut self, value: &mut f64, dt: f64, omega:f64) -> bool {
        let delta = *value - self.target;
        let rate = self.velocity + omega * delta;
        let decay = (-omega * dt).exp();
        *value = self.target + (delta + rate * dt) * decay;
        self.velocity = (self.velocity - omega * rate * dt) * decay;
        if (*value - self.target).abs() < 0.0005 && self.velocity.abs() < 0.01 {
            *value = self.target;
            self.velocity = 0.;
            false
        } else {
            true
        }
    }
}
