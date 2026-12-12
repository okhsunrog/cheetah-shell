//! Render the shell's quick-settings component as a separate Wayland client.
//! The toggles operate locally so this benchmark never changes system devices.
use slint::ComponentHandle;

slint::slint! {
    #[edition = "1.19"]
    import { ShadePage } from "ui/pages.slint";
    export component SettingsBench inherits Window {
        title: "Settings comparison";
        in-out property <bool> locked;
        in-out property <bool> side: true;
        ShadePage {
            clock: "12:30"; date: "12.12.2026"; battery: "Батарея · 90%";
            network: "Подключено"; sound: "Включён"; radio: true; audible: true;
            rotation-locked: root.locked; toggle-rotation => {root.locked = !root.locked;}
            beside-camera: root.side; toggle-bar => {root.side = !root.side;}
        }
    }
}

fn main() -> Result<(), slint::PlatformError> {
    slint::BackendSelector::new()
        .backend_name("winit".into())
        .renderer_name("femtovg".into())
        .require_opengl_es()
        .select()?;
    slint::set_xdg_app_id("org.cheetah.SettingsBench")?;
    SettingsBench::new()?.run()
}
