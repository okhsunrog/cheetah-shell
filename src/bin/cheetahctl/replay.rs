//! Translate validated input into test socket commands. Files cannot supply
//! arbitrary commands, and playback never waits for real-time delays.
use super::send;
use anyhow::{Context, Result, ensure};
use cheetah_shell::{
    recording::{Event, Recording, Scene},
    tuning::Tuning,
};
use serde_json::Value;
use std::{io::Read, path::Path};

fn run(command: &str) -> Result<Value> {
    Ok(serde_json::from_slice(
        &send(command).with_context(|| format!("replay {command}"))?,
    )?)
}

fn tune(values: [f64; 5]) -> Result<()> {
    for (name, value) in Tuning::PARAMETERS.into_iter().zip(values) {
        run(&format!("tune {name} {value}"))?;
    }
    Ok(())
}

fn advance(mut us: u64) -> Result<()> {
    while us > 0 {
        let step = us.min(60_000_000);
        run(&format!("advance {step}us"))?;
        us -= step;
    }
    Ok(())
}

fn point([x, y]: [f64; 2], size: [u64; 2]) -> String {
    let px = |f: f64, n: u64| ((f * n as f64).round() as u64).min(n - 1);
    format!("{} {}", px(x, size[0]), px(y, size[1]))
}

fn size(state: &Value) -> Result<[u64; 2]> {
    let length = |key: &str| {
        state[key]
            .as_u64()
            .filter(|n| *n > 0)
            .context("invalid output size")
    };
    Ok([length("width")?, length("height")?])
}

pub(super) fn play(path: &Path) -> Result<Value> {
    let mut data = Vec::new();
    const LIMIT: u64 = 4 * 1024 * 1024;
    std::fs::File::open(path)?
        .take(LIMIT + 1)
        .read_to_end(&mut data)?;
    ensure!(data.len() as u64 <= LIMIT, "trace too large");
    let trace: Recording = serde_json::from_slice(&data)?;
    trace.validate()?;
    let before = run("inspect")?;
    ensure!(
        before["recording"] == false,
        "stop the active recording first"
    );
    ensure!(
        before["focus"]["pointer_down"] == false,
        "release the pointer first"
    );
    ensure!(
        before["focus"]["contacts"] == 0,
        "finish the active contact first"
    );
    ensure!(
        before["tasks"] == trace.tasks,
        "recording expects {} initial tasks, got {}",
        trace.tasks,
        before["tasks"]
    );
    let result = play_validated(trace);
    if result.is_err() {
        let _ = run("cancel");
    }
    result
}

fn play_validated(trace: Recording) -> Result<Value> {
    run("pause")?;
    let mut output = size(&run(&format!("rotate {}", trace.rotation))?)?;
    // Return to a known detent before replaying a gesture on the same display.
    run("tune reset")?;
    match trace.scene {
        Scene::App | Scene::Settings => {
            let tasks = run("inspect tasks")?;
            let entry = &tasks["tasks"][trace.row];
            ensure!(
                (entry["kind"] == "settings") == (trace.scene == Scene::Settings),
                "starting task kind differs"
            );
            let id = entry["id"].as_u64().context("missing starting task")?;
            run(&format!("activate {id}"))?;
        }
        Scene::Overview if trace.tasks > 0 => {
            run(&format!("scene overview {}", trace.row))?;
        }
        other => {
            run(&format!("scene {}", other.name()))?;
        }
    }
    advance(2_000_000)?;
    if trace.drawer_open {
        run("scene drawer")?;
        advance(500_000)?;
    }
    if trace.shade_open {
        run("scene shade")?;
        advance(500_000)?;
    }
    tune(trace.tuning)?;
    let mut last = 0;
    for sample in trace.samples {
        advance(sample.us - last)?;
        last = sample.us;
        let command = match sample.event {
            Event::Down(slot, p) => format!("touch down {slot} {}", point(p, output)),
            Event::Move(slot, p) => format!("touch move {slot} {}", point(p, output)),
            Event::Up(slot) => format!("touch up {slot}"),
            Event::Cancel => "cancel".to_owned(),
            Event::Pointer(p) => format!("pointer move {}", point(p, output)),
            Event::Press => "pointer down".to_owned(),
            Event::Release => "pointer up".to_owned(),
            Event::Scroll(dy) => format!("pointer scroll {dy}"),
            Event::Scene(scene) => format!("scene {}", scene.name()),
            Event::Rotate(angle) => {
                output = size(&run(&format!("rotate {angle}"))?)?;
                continue;
            }
            Event::Tune(values) => {
                tune(values)?;
                continue;
            }
            Event::Tick => continue,
        };
        run(&command)?;
    }
    advance(trace.duration_us - last)?;
    run("inspect")
}
