//! Exercise the real drawer widget through Slint's selectable window renderers.
//! SLINT_DEBUG_PERFORMANCE=refresh_lazy,console reports rendered frames.
use slint::{ComponentHandle, ModelRc, Timer, TimerMode, VecModel};
use std::time::{Duration, Instant};

slint::slint! {
    #[edition = "1.19"]
    import { AppDrawer, AppTile } from "ui/pages.slint";
    export component DrawerBench inherits Window {
        in property <float> progress;
        in property <[AppTile]> tiles;
        in property <[AppTile]> suggestions;
        background: #204345;
        AppDrawer {
            x: 0; y: (parent.height - 120px) * (1 - root.progress);
            width: parent.width; height: parent.height;
            apps: root.tiles; suggestions: root.suggestions;
            shelf-height: 120px; columns: 4; pages: 2;
        }
    }
}

fn main() -> Result<(), slint::PlatformError> {
    let mode = std::env::args()
        .nth(1)
        .ok_or("expected femtovg, femtovg-wgpu, vello, skia-gl or skia-vk")?;
    let selector = slint::BackendSelector::new().backend_name("winit".into());
    match mode.as_str() {
        "femtovg" => selector.renderer_name(mode).require_opengl_es(),
        "femtovg-wgpu" => selector.renderer_name(mode).require_vulkan(),
        "vello" => selector.renderer_name(mode),
        #[cfg(feature = "bench-skia")]
        "skia-gl" => selector
            .renderer_name("skia-opengl".into())
            .require_opengl_es(),
        #[cfg(feature = "bench-skia")]
        "skia-vk" => selector.renderer_name("skia".into()).require_vulkan(),
        _ => return Err(format!("unavailable renderer: {mode}").into()),
    }
    .select()?;
    let ui = DrawerBench::new()?;
    let tiles: Vec<_> = (0..24)
        .map(|i| AppTile {
            app_index: i,
            title: format!("Приложение {}", i + 1).into(),
            initial: char::from(b'A' + i as u8).to_string().into(),
            ..Default::default()
        })
        .collect();
    ui.set_suggestions(ModelRc::new(VecModel::from(tiles[..5].to_vec())));
    ui.set_tiles(ModelRc::new(VecModel::from(tiles)));
    ui.window().set_fullscreen(true);
    ui.show()?;
    let start = Instant::now();
    let timer = Timer::default();
    let weak = ui.as_weak();
    timer.start(TimerMode::Repeated, Duration::from_millis(4), move || {
        let elapsed = start.elapsed().as_secs_f32();
        if elapsed >= 12. {
            slint::quit_event_loop().unwrap();
        } else if let Some(ui) = weak.upgrade() {
            ui.set_progress(1. - (elapsed.rem_euclid(2.) - 1.).abs());
        }
    });
    slint::run_event_loop()
}
