use crate::{input::Input, panel::Rotation};
use anyhow::{Result, anyhow};
use smithay::reexports::calloop::{LoopHandle, channel};

#[zbus::proxy(
    interface = "net.hadess.SensorProxy",
    default_service = "net.hadess.SensorProxy",
    default_path = "/net/hadess/SensorProxy",
    gen_async = false
)]
trait Sensor {
    fn claim_accelerometer(&self) -> zbus::Result<()>;
    #[zbus(property)]
    fn accelerometer_orientation(&self) -> zbus::Result<String>;
}

pub fn listen(handle: &LoopHandle<'_, Input>) -> Result<()> {
    let (tx, rx) = channel::channel();
    handle
        .insert_source(rx, |event, _, input| {
            if let channel::Event::Msg(orientation) = event {
                input.orientation = orientation;
                input.redraw = true;
            }
        })
        .map_err(|e| anyhow!("register accelerometer: {e}"))?;
    std::thread::spawn(move || {
        if let Err(e) = watch(tx) {
            tracing::warn!(%e,"accelerometer unavailable");
        }
    });
    Ok(())
}
fn watch(tx: channel::Sender<Rotation>) -> Result<()> {
    let bus = zbus::blocking::Connection::system()?;
    let proxy = SensorProxy::new(&bus)?;
    proxy.claim_accelerometer()?;
    let changes = proxy.receive_accelerometer_orientation_changed();
    let publish = |value: &str| -> Result<()> {
        let orientation = match value {
            "normal" => Rotation::Upright,
            "left-up" => Rotation::Right,
            "right-up" => Rotation::Left,
            "bottom-up" => Rotation::Down,
            _ => return Ok(()),
        };
        tx.send(orientation).map_err(|_| anyhow!("session ended"))
    };
    publish(&proxy.accelerometer_orientation()?)?;
    for change in changes {
        publish(&change.get()?)?;
    }
    Ok(())
}
