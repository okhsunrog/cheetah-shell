//! Higher CPU clocks while an application starts. The device is from the
//! phone's kernel (drivers/cpufreq/cpu-burst.c); without it nothing happens.
use std::{
    fs::{File, OpenOptions},
    io::Write,
    time::Duration,
};

const DEVICE: &str = "/dev/cpu-burst";

/// The kernel takes the clocks back when the time is over or the shell is gone.
#[derive(Default)]
pub struct Burst(Option<File>);

impl Burst {
    /// From now on for `time`, instead of what was asked before.
    pub fn hold(&mut self, time: Duration) {
        if self.0.is_none() {
            self.0 = OpenOptions::new().write(true).open(DEVICE).ok();
        }
        if let Some(device) = &mut self.0 {
            let _ = device.write_all(time.as_millis().to_string().as_bytes());
        }
    }
}
