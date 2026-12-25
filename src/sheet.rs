use std::time::Instant;

#[derive(Default)]
pub struct Sheet {
    pub position: f64,
    target: f64,
    drag: Option<(f64, f64, Instant)>,
    settle: Option<(Instant, f64)>,
}
impl Sheet {
    /// Revoke focus as soon as opening starts. Restore it after the last closing sample.
    pub fn engaged(&self) -> bool {
        self.target > 0. || self.position > 0.
    }
    pub fn begin(&mut self, y: f64, now: Instant) {
        self.settle = None;
        self.drag = Some((y, self.position, now));
    }
    pub fn held(&self) -> bool {
        self.drag.is_some()
    }
    pub fn motion(&mut self, y: f64) {
        if let Some((origin, start, _)) = self.drag {
            self.position = (start + y - origin).clamp(0., 1.);
        }
    }
    pub fn end(&mut self, y: f64, now: Instant) {
        self.motion(y);
        let Some((origin, _, start)) = self.drag.take() else {
            return;
        };
        let dy = y - origin;
        let fast =
            dy.abs() > 0.05 && dy.abs() / now.duration_since(start).as_secs_f64().max(0.001) > 0.8;
        self.target = if if fast { dy > 0. } else { self.position >= 0.5 } {
            1.
        } else {
            0.
        };
        self.settle = (self.target != self.position).then_some((now, self.position));
    }
    pub fn cancel(&mut self, now: Instant) {
        self.drag = None;
        self.settle = (self.target != self.position).then_some((now, self.position));
    }
    pub fn open(&mut self, now: Instant) {
        self.target = 1.;
        self.cancel(now);
    }
    pub fn close(&mut self, now: Instant) {
        self.target = 0.;
        self.cancel(now);
    }
    pub fn tick(&mut self, now: Instant) -> bool {
        let Some((start, from)) = self.settle else {
            return false;
        };
        let t = (now.duration_since(start).as_secs_f64()
            / cheetah_look::SHEET_DURATION.as_secs_f64())
        .min(1.);
        self.position = self.target + (from - self.target) * cheetah_look::sheet_remaining(t);
        if t >= 1. {
            self.settle = None;
        }
        true
    }
    /// Stop claiming input when the closing edge has already rounded to
    /// zero visible pixels. An opening sheet still blocks immediately.
    pub fn tick_on_output(&mut self, now: Instant, height: i32) {
        if self.tick(now) && self.target == 0. && self.position * f64::from(height) < 0.5 {
            self.position = 0.;
            self.settle = None;
        }
    }

    pub fn animating(&self) -> bool {
        self.settle.is_some()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;
    #[test]
    fn cancel_restores_the_original_detent_and_a_flick_can_open() {
        let t = Instant::now();
        let mut s = Sheet::default();
        s.begin(0., t);
        s.motion(0.35);
        assert_eq!(s.position, 0.35);
        s.cancel(t);
        s.tick(t + Duration::from_secs(1));
        assert_eq!(s.position, 0.);
        s.begin(0., t);
        s.end(0.15, t + Duration::from_millis(90));
        s.tick(t + Duration::from_secs(1));
        assert_eq!(s.position, 1.);
        s.begin(0.8, t);
        s.motion(0.6);
        s.cancel(t);
        s.tick(t + Duration::from_secs(1));
        assert_eq!(s.position, 1.);
    }

    #[test]
    fn closing_sheet_releases_input_on_its_last_visible_pixel() {
        let start = Instant::now();
        let mut sheet = Sheet {
            position: 1.,
            ..Default::default()
        };
        sheet.close(start);
        sheet.tick_on_output(start + Duration::from_millis(190), 800);
        assert!(sheet.engaged());
        sheet.tick_on_output(start + Duration::from_millis(210), 800);
        assert_eq!(sheet.position, 0.);
        assert!(!sheet.engaged() && !sheet.animating());
        sheet.open(start + Duration::from_millis(211));
        assert!(sheet.engaged());
    }
}
