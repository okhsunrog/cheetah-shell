//! In-memory navigation parameters shared with the test driver.
use std::time::Duration;
pub const HOLD: Duration = Duration::from_millis(110);

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Tuning {
    pub travel_dp: f64,
    pub hold: Duration,
    pub fling_dp_s: f64,
    pub switch_bias: f64,
    pub spring_rate: f64,
}

impl Default for Tuning {
    fn default() -> Self {
        Self {
            travel_dp: 36.,
            hold: HOLD,
            fling_dp_s: 1100.,
            switch_bias: 1.2,
            spring_rate: 22.,
        }
    }
}

impl Tuning {
    pub const PARAMETERS: [&'static str; 5] = [
        "hold-ms",
        "travel-dp",
        "fling-dp-s",
        "switch-bias",
        "spring-rate",
    ];

    pub fn value(self, name: &str) -> Option<f64> {
        match name {
            "hold-ms" => Some(self.hold.as_secs_f64() * 1000.),
            "travel-dp" => Some(self.travel_dp),
            "fling-dp-s" => Some(self.fling_dp_s),
            "switch-bias" => Some(self.switch_bias),
            "spring-rate" => Some(self.spring_rate),
            _ => None,
        }
    }

    pub fn set(&mut self, name: &str, value: f64) -> Result<(), &'static str> {
        match name {
            "hold-ms" if (20. ..=1000.).contains(&value) => {
                self.hold = Duration::from_secs_f64(value / 1000.)
            }
            "travel-dp" if (4. ..=180.).contains(&value) => self.travel_dp = value,
            "fling-dp-s" if (100. ..=8000.).contains(&value) => self.fling_dp_s = value,
            "switch-bias" if (0.25..=4.).contains(&value) => self.switch_bias = value,
            "spring-rate" if (2. ..=80.).contains(&value) => self.spring_rate = value,
            _ => return Err("unknown tuning parameter or value out of range"),
        }
        Ok(())
    }
}
