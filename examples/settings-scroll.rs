//! Same Settings tree, scale and trajectory for both Wayland renderers.
//! This measures uncached UI rendering, separately from compositor reuse.
use slint::{ComponentHandle, Timer, TimerMode};
use std::time::{Duration, Instant};

slint::slint! {
    #[edition = "1.19"]
    #[library_path(material) = ".deps/material/material.slint"]
    import { SettingsPage, Preferences } from "ui/settings.slint";
    export component ScrollBench inherits Window {
        title: "Settings scroll";
        callback scroll(length);
        scroll(y) => { Preferences.scroll-y = y; }
        SettingsPage {
            width: parent.width; height: parent.height;
            capacity: 96; radio: 1; audible: 1; auto-rotate: true; beside-camera: true;
        }
    }
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let backend = slint::BackendSelector::new().backend_name("winit".into());
    match std::env::args().nth(1).as_deref() {
        Some("gles") => backend.renderer_name("femtovg".into()).require_opengl_es(),
        Some("vulkan") => backend
            .renderer_name("femtovg-wgpu".into())
            .require_vulkan(),
        _ => return Err("expected gles or vulkan".into()),
    }
    .select()?;
    slint::set_xdg_app_id("org.cheetah.ScrollBench")?;
    let ui = ScrollBench::new()?;
    ui.window()
        .set_fullscreen(!std::env::args().any(|arg| arg == "--windowed"));
    ui.show()?;
    let start = Instant::now();
    let timer = Timer::default();
    let weak = ui.as_weak();
    let mut reported = false;
    timer.start(TimerMode::Repeated, Duration::from_millis(4), move || {
        let elapsed = start.elapsed().as_secs_f32();
        if elapsed >= 12. {
            slint::quit_event_loop().unwrap();
        } else if let Some(ui) = weak.upgrade() {
            if !reported && elapsed > 1. {
                eprintln!(
                    "settings {:?} scale {}",
                    ui.window().size(),
                    ui.window().scale_factor()
                );
                reported = true;
            }
            let p = 1. - (elapsed.rem_euclid(2.) - 1.).abs();
            ui.invoke_scroll(-400. * p * p * (3. - 2. * p));
        }
    });
    slint::run_event_loop()?;
    Ok(())
}
