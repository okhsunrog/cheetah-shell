//! Virtual pointer for the isolated Sway integration test.
use anyhow::Result;
use std::io::{self, BufRead};
use wayland_client::{
    Connection, Dispatch, QueueHandle, delegate_noop,
    globals::{GlobalListContents, registry_queue_init},
    protocol::{wl_pointer::ButtonState, wl_registry},
};
use wayland_protocols_wlr::virtual_pointer::v1::client::{
    zwlr_virtual_pointer_manager_v1::ZwlrVirtualPointerManagerV1,
    zwlr_virtual_pointer_v1::ZwlrVirtualPointerV1,
};
struct Driver;
impl Dispatch<wl_registry::WlRegistry, GlobalListContents> for Driver {
    fn event(
        _: &mut Self,
        _: &wl_registry::WlRegistry,
        _: wl_registry::Event,
        _: &GlobalListContents,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}
delegate_noop!(Driver: ignore ZwlrVirtualPointerManagerV1);
delegate_noop!(Driver: ignore ZwlrVirtualPointerV1);
fn main() -> Result<()> {
    let conn = Connection::connect_to_env()?;
    let (globals, mut queue) = registry_queue_init::<Driver>(&conn)?;
    let q = queue.handle();
    let manager: ZwlrVirtualPointerManagerV1 = globals.bind(&q, 1..=1, ())?;
    let pointer = manager.create_virtual_pointer(None, &q, ());
    queue.roundtrip(&mut Driver)?;
    // The test reads this acknowledgement before opening the nested window.
    println!("ready");
    for (time, line) in io::stdin().lock().lines().enumerate() {
        let line = line?;
        match line.as_str() {
            "press" => pointer.button(time as u32, 0x110, ButtonState::Pressed),
            "release" => pointer.button(time as u32, 0x110, ButtonState::Released),
            coords => {
                let (x, y) = coords.split_once(' ').unwrap_or(("200", coords));
                pointer.motion_absolute(time as u32, x.parse()?, y.parse()?, 400, 800);
            }
        }
        pointer.frame();
        queue.roundtrip(&mut Driver)?;
    }
    Ok(())
}
