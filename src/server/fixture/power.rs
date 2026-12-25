use super::*;
use wayland_client::WEnum;
use wayland_protocols_wlr::output_power_management::v1::client::{
    zwlr_output_power_manager_v1::ZwlrOutputPowerManagerV1,
    zwlr_output_power_v1::{self as power, ZwlrOutputPowerV1},
};

pub(super) type Manager = ZwlrOutputPowerManagerV1;
delegate_noop!(Client: ignore ZwlrOutputPowerManagerV1);

impl Dispatch<ZwlrOutputPowerV1, ()> for Client {
    fn event(
        s: &mut Self,
        _: &ZwlrOutputPowerV1,
        event: power::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let power::Event::Mode { mode } = event {
            s.lit.push(mode == WEnum::Value(power::Mode::On));
        }
    }
}

#[test]
fn clients_learn_that_the_display_went_dark_but_cannot_change_it() {
    let mut f = Fixture::new();
    let manager = f.client.power.clone().unwrap();
    let output = f.client.output.clone().unwrap();
    let power = manager.get_output_power(&output, &f.queue.handle(), ());
    f.sync();
    for lit in [true, false, false, true] {
        f.server.publish_power(lit);
        f.sync();
    }
    assert_eq!(f.client.lit, [true, false, true]);
    power.set_mode(power::Mode::Off);
    f.sync();
    assert_eq!(f.client.lit, [true, false, true, true]);
    power.destroy();
    f.sync();
    f.server.publish_power(false);
    f.sync();
    assert_eq!(f.client.lit.len(), 4);
    // Whoever comes while it is dark hears that first.
    manager.get_output_power(&output, &f.queue.handle(), ());
    f.sync();
    assert_eq!(f.client.lit.last(), Some(&false));
}
