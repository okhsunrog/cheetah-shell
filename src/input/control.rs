//! Only enabled on the standalone test output. One request in flight, ordered
//! by completed frames. No socket I/O or PNG compression on the render thread.
use super::{ClientEvent, KeyState, NamedKey, Reason, ShellState, Touch};
use crate::wm::{Content, TaskId, View};
use crate::{backend::Backend, panel::Rotation, server::Server};
use anyhow::{Context, Result, bail, ensure};
use cheetah_shell::recording::{Event, Recording, Scene};
use smithay::{
    reexports::calloop::{LoopHandle, channel},
    utils::{Physical, Size},
};
use std::{
    cell::RefCell,
    io::{BufRead, BufReader, Read, Write},
    os::unix::{
        fs::PermissionsExt,
        net::{UnixListener, UnixStream},
    },
    path::PathBuf,
    rc::Rc,
    sync::mpsc,
    time::{Duration, Instant},
};

enum Reply {
    Trace(Recording),
    Text(String),
    Pixels(Size<i32, Physical>, Vec<u8>),
}
struct Request {
    command: String,
    reply: mpsc::Sender<Reply>,
}
type Inbox = Rc<RefCell<Option<Request>>>;
pub struct Control {
    path: PathBuf,
    display: String,
    incoming: Inbox,
    pending: Option<Request>,
    fingers: [bool; 16],
    pressed: bool,
    start: Instant,
    damage: serde_json::Value,
}

fn serve(stream: &mut UnixStream, tx: &channel::Sender<Request>) -> Result<bool> {
    stream.set_read_timeout(Some(Duration::from_secs(2)))?;
    stream.set_write_timeout(Some(Duration::from_secs(5)))?;
    let mut command = String::new();
    BufReader::new(stream.take(257)).read_line(&mut command)?;
    ensure!(
        command.ends_with('\n') && command.len() <= 256,
        "bad command"
    );
    if command.trim_ascii() == "quit" {
        // Commands are serialized here. Once accepted, shutdown must not
        // depend on the caller reading every byte of the reply. Dropping
        // the last sender wakes calloop with Event::Closed.
        let _ = stream.write_all(b"{}\n");
        return Ok(true);
    }
    let (reply, rx) = mpsc::channel();
    tx.send(Request { command, reply })
        .map_err(|_| anyhow::anyhow!("session ended"))?;
    match rx.recv()? {
        Reply::Trace(trace) => {
            serde_json::to_writer(&mut *stream, &trace)?;
            writeln!(stream)?;
        }
        Reply::Text(text) => writeln!(stream, "{text}")?,
        Reply::Pixels(size, pixels) => {
            let mut enc = png::Encoder::new(stream, size.w as u32, size.h as u32);
            enc.set_color(png::ColorType::Rgba);
            enc.set_depth(png::BitDepth::Eight);
            let mut writer = enc.write_header()?;
            writer.write_image_data(&pixels)?;
            writer.finish()?;
        }
    }
    Ok(false)
}

impl Drop for Control {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.path);
    }
}

impl Control {
    pub fn listen(
        handle: &LoopHandle<'_, ShellState>,
        start: Instant,
        display: String,
    ) -> Result<Self> {
        let path = cheetah_shell::control_path::socket()?;
        let listener =
            UnixListener::bind(&path).with_context(|| format!("bind {}", path.display()))?;
        let incoming = Inbox::default();
        let control = Self {
            path,
            display,
            incoming: incoming.clone(),
            pending: None,
            fingers: [false; 16],
            pressed: false,
            start,
            damage: serde_json::Value::Null,
        };
        std::fs::set_permissions(&control.path, std::fs::Permissions::from_mode(0o600))?;
        let (tx, rx) = channel::channel();
        handle
            .insert_source(rx, move |event, _, input| match event {
                channel::Event::Msg(request) => {
                    incoming.replace(Some(request));
                }
                channel::Event::Closed => input.close = true,
            })
            .map_err(|e| anyhow::anyhow!(e.error))?;
        std::thread::Builder::new()
            .name("test-control".into())
            .spawn(move || {
                for mut stream in listener.incoming().flatten() {
                    match serve(&mut stream, &tx) {
                        Ok(true) => break,
                        Ok(false) => {}
                        Err(err) => {
                            let _ = writeln!(stream, "ERR {err}");
                        }
                    }
                }
            })?;
        tracing::info!(path=?control.path,"test control listening");
        Ok(control)
    }

    pub fn damage(
        &mut self,
        id: crate::presentation::FrameId,
        repair: &[crate::panel::Rect],
        changes: Option<&[crate::panel::Rect]>,
    ) {
        let rectangles = |rects: &[crate::panel::Rect]| {
            rects
                .iter()
                .map(|r| [r.loc.x, r.loc.y, r.size.w, r.size.h])
                .collect::<Vec<_>>()
        };
        self.damage = serde_json::json!({"frame":id.raw(), "repair":rectangles(repair),"changes":changes.map(rectangles)});
    }

    pub fn dispatch(
        &mut self,
        input: &mut ShellState,
        backend: &mut Backend,
        rotation: &mut Option<Rotation>,
        ui: &mut crate::shell_ui::ShellUi,
        server: &Server,
        timings: Option<&cheetah_shell::timing::Report>,
    ) {
        let Some(req) = self.incoming.take() else {
            return;
        };
        let args: Vec<_> = req.command.split_ascii_whitespace().collect();
        if matches!(args.as_slice(), ["inspect", "timeline" | "stats"]) {
            let reply = match timings {
                None => "ERR frame recording not enabled".to_owned(),
                Some(report) if args[1] == "stats" => serde_json::json!({
                    "frame":frame_id(input),
                    "totals":report.totals,
                    "gpu_timer":report.gpu_timer,
                })
                .to_string(),
                Some(report) => serde_json::to_string(report).unwrap(),
            };
            let _ = req.reply.send(Reply::Text(reply));
            return;
        }
        if args == ["inspect", "damage"] {
            let _ = req.reply.send(Reply::Text(self.damage.to_string()));
            return;
        }
        if args == ["screenshot"] {
            let reply = if input.shown().is_some_and(|s| s.shell.is_some())
                && !input.lock.held()
                && !server.lock.held()
            {
                match backend.test_pixels() {
                    Ok((size, pixels)) => Reply::Pixels(size, pixels),
                    Err(error) => Reply::Text(format!("ERR {error}")),
                }
            } else {
                Reply::Text("ERR protected or unavailable output".into())
            };
            let _ = req.reply.send(reply);
            return;
        }
        if let ["inspect", "hit", x, y] = args.as_slice() {
            let reply = match hit_test(input, server, x, y) {
                Ok(hit) => hit.to_string(),
                Err(error) => format!("ERR {error}"),
            };
            let _ = req.reply.send(Reply::Text(reply));
            return;
        }
        if args == ["record", "stop"] {
            if self.pressed || self.fingers.contains(&true) {
                let _ = req
                    .reply
                    .send(Reply::Text("ERR finish the active contact first".into()));
                return;
            }
            let result = input.playground.as_mut().unwrap().stop(Instant::now());
            let _ = req.reply.send(match result {
                Ok(trace) => Reply::Trace(trace),
                Err(e) => Reply::Text(format!("ERR {e}")),
            });
            return;
        }
        match self.apply(&args, input, backend, rotation, ui) {
            Ok(()) => {
                let inspect = args.first() == Some(&"inspect") || args == ["tune"];
                self.pending = Some(req);
                if inspect {
                    // Inspection must not manufacture a frame or alter damage history.
                    let rotation = input.playground.as_ref().unwrap().rotation;
                    self.finish(input, server, rotation, ui);
                } else {
                    input.requests.request(Reason::Output);
                }
            }
            Err(err) => {
                let _ = req.reply.send(Reply::Text(format!("ERR {err}")));
            }
        }
    }

    fn apply(
        &mut self,
        args: &[&str],
        input: &mut ShellState,
        backend: &mut Backend,
        rotation: &mut Option<Rotation>,
        ui: &mut crate::shell_ui::ShellUi,
    ) -> Result<()> {
        let wall = Instant::now();
        let now = input.motion_time(wall);
        let us = now.saturating_duration_since(self.start).as_micros() as u64;
        let size = backend.size();
        let point = |x: &str, y: &str| -> Result<[f64; 2]> {
            let (x, y) = (x.parse::<u32>()?, y.parse::<u32>()?);
            ensure!(x < size.w as u32 && y < size.h as u32, "outside output");
            Ok([x as f64 / size.w as f64, y as f64 / size.h as f64])
        };
        match args {
            ["inspect"]
            | [
                "inspect",
                "focus" | "tasks" | "scene" | "textures" | "gesture" | "surfaces" | "lifecycle",
            ] => {}
            ["overlay", mode] => {
                input.playground.as_mut().unwrap().overlay = super::diagnostics::Mode::parse(mode)?
            }
            ["cancel"] => {
                self.fingers.fill(false);
                self.pressed = false;
                input.cancel(now);
                input.playground.as_mut().unwrap().add(now, Event::Cancel);
            }
            ["record", "start"] => {
                ensure!(
                    !self.pressed && !self.fingers.contains(&true),
                    "release touches first"
                );
                input.start_recording(now)?;
            }
            ["tune"] => {}
            ["tune", "reset"] => input.wm.lift.tuning = Default::default(),
            ["tune", name, value] => input
                .wm
                .lift
                .tuning
                .set(name, value.parse()?)
                .map_err(anyhow::Error::msg)?,
            ["status", "system"] => ui.test_status(None),
            ["pressure", "memory"] => {
                input.updates.pressure = Some(crate::lifecycle::Pressure::Critical)
            }
            ["status", clock, battery, signs @ ..] => {
                let time = chrono::NaiveTime::parse_from_str(clock, "%H:%M")?;
                let battery = battery.parse::<i32>()?;
                ensure!(
                    (0..=100).contains(&battery),
                    "expected a percentage from 0 to 100"
                );
                let mut status = ui.status().clone();
                status.clock = time.format("%H:%M").to_string();
                status.battery = battery;
                for sign in signs {
                    ensure!(status.simulate(sign), "unknown sign {sign}");
                }
                ui.test_status(Some(status));
            }
            ["activate" | "close", raw] => {
                let id = TaskId(raw.parse()?);
                ensure!(input.wm.index(id).is_some(), "unknown task {}", id.0);
                if args[0] == "close" {
                    input.wm.request_close(id);
                } else {
                    self.pressed = false;
                    self.fingers.fill(false);
                    input.cancel(now);
                    input.shade = Default::default();
                    input.drawer = Default::default();
                    input.cards = Default::default();
                    input.wm.activate(id, now);
                }
            }
            ["pause"] | ["resume"] | ["advance", _] => {
                let delta = if let ["advance", dt] = args {
                    let delta = if let Some(us) = dt.strip_suffix("us") {
                        Duration::from_micros(us.parse()?)
                    } else {
                        Duration::from_millis(dt.strip_suffix("ms").unwrap_or(dt).parse()?)
                    };
                    ensure!(delta <= Duration::from_secs(60), "maximum step is 60000ms");
                    delta
                } else {
                    Duration::ZERO
                };
                input
                    .playground
                    .as_mut()
                    .unwrap()
                    .set_time(wall, args[0] != "resume", delta);
            }
            ["scene", "overview", index] => {
                let index = index.parse::<usize>()?;
                ensure!(index < input.wm.tasks().len(), "unknown overview row");
                self.fingers.fill(false);
                self.pressed = false;
                input.cancel(now);
                input.shade = Default::default();
                input.drawer = Default::default();
                input.cards = Default::default();
                input.wm.lift.center_card(index, now);
            }
            ["scene", name] => {
                let key = match *name {
                    "home" => NamedKey::F1,
                    "drawer" => NamedKey::F2,
                    "shade" => NamedKey::F3,
                    "overview" => NamedKey::F4,
                    "app" => NamedKey::F5,
                    "settings" => NamedKey::F1,
                    _ => bail!("unknown scene"),
                };
                self.fingers.fill(false);
                self.pressed = false;
                input.playground_key(key, wall);
                if *name == "settings" {
                    input.show_settings(now);
                    input
                        .playground
                        .as_mut()
                        .unwrap()
                        .add(now, Event::Scene(Scene::Settings));
                }
            }
            ["rotate", angle] => {
                let r = match *angle {
                    "0" => Rotation::Upright,
                    "90" => Rotation::Right,
                    "180" => Rotation::Down,
                    "270" => Rotation::Left,
                    _ => bail!("expected 0, 90, 180 or 270"),
                };
                backend.resize_test_output(matches!(r, Rotation::Right | Rotation::Left))?;
                input.cancel(now);
                self.fingers.fill(false);
                self.pressed = false;
                *rotation = Some(r);
                input
                    .playground
                    .as_mut()
                    .unwrap()
                    .add(now, Event::Rotate(angle.parse()?));
            }
            ["mode", size] => {
                let size = match *size {
                    "1440x3120" => (1440, 3120),
                    "1080x2340" => (1080, 2340),
                    _ => bail!("expected 1440x3120 or 1080x2340"),
                };
                backend.set_test_mode(size)?;
                input.cancel(now);
                self.fingers.fill(false);
                self.pressed = false;
                // Recorded input is in fractions of the output and the
                // logical layout is the same. Only the cancel matters.
                input.playground.as_mut().unwrap().add(now, Event::Cancel);
            }
            ["touch", op, rest @ ..] => {
                ensure!(!self.pressed, "release pointer first");
                let sample = match (*op, rest) {
                    ("cancel", []) => {
                        self.fingers.fill(false);
                        Touch::Cancel
                    }
                    (_, [id, coords @ ..]) => {
                        let id = id.parse::<usize>()?;
                        let held = self.fingers.get_mut(id).context("expected slot 0..15")?;
                        let slot = Some(id as u32).into();
                        match (*op, coords, *held) {
                            ("down", [x, y], false) => {
                                let pos = point(x, y)?;
                                *held = true;
                                Touch::Down(slot, pos)
                            }
                            ("move", [x, y], true) => Touch::Motion(slot, point(x, y)?),
                            ("up", [], true) => {
                                *held = false;
                                Touch::Up(slot)
                            }
                            _ => bail!("invalid touch sequence or coordinates"),
                        }
                    }
                    _ => bail!("invalid touch command"),
                };
                input.touch(sample, us, now);
                input.touch(Touch::Frame, us, now);
            }
            ["pointer", op, rest @ ..] => {
                ensure!(!self.fingers.contains(&true), "release touches first");
                match (*op, rest) {
                    ("move", [x, y]) => {
                        let [x, y] = point(x, y)?;
                        input
                            .playground
                            .as_mut()
                            .unwrap()
                            .add(now, Event::Pointer([x, y]));
                        input.router.pointer = input.content(x, y);
                        input.motion(input.router.pointer, now);
                    }
                    ("down", []) if !self.pressed => {
                        self.pressed = true;
                        let [l, t, w, h] = input.viewport;
                        let [x, y] = input.router.pointer;
                        input.playground.as_mut().unwrap().add(
                            now,
                            Event::Pointer([(x * w + l).clamp(0., 1.), (y * h + t).clamp(0., 1.)]),
                        );
                        input.playground.as_mut().unwrap().add(now, Event::Press);
                        input.down(input.router.pointer, now);
                    }
                    ("up", []) if self.pressed => {
                        self.pressed = false;
                        input.playground.as_mut().unwrap().add(now, Event::Release);
                        input.up(now);
                    }
                    ("scroll", [dy]) if input.over_app(input.router.pointer) => {
                        let amount = dy.parse::<i16>()?;
                        input
                            .playground
                            .as_mut()
                            .unwrap()
                            .add(now, Event::Scroll(amount));
                        input.router.client_events.push(ClientEvent::Scroll(amount));
                    }
                    _ => bail!("invalid pointer command or target"),
                }
            }
            ["volume", direction @ ("up" | "down")] => {
                let steps = if *direction == "up" { 1 } else { -1 };
                input.router.events.push(super::ShellEvent::Volume(steps));
            }
            [
                "volume",
                direction @ ("up" | "down"),
                op @ ("press" | "release"),
            ] => {
                let step = if *direction == "up" { 1 } else { -1 };
                input.volume_key(step, *op == "press", wall);
            }
            ["power", op @ ("press" | "release")] => input.power_key(*op == "press", wall),
            ["key", code] => {
                let code = code.parse::<u32>()?;
                ensure!((1..=767).contains(&code), "invalid evdev code");
                for state in [KeyState::Pressed, KeyState::Released] {
                    let code = (code + 8).into();
                    if !input.media_key(code, state) {
                        input.forward_key(code, state, (us / 1000) as u32);
                    }
                }
            }
            _ => bail!("unknown command, see cheetahctl --help"),
        }
        if matches!(args, ["tune", _, ..]) {
            input
                .playground
                .as_mut()
                .unwrap()
                .add(now, Event::Tune(input.wm.lift.tuning.values()));
        }
        Ok(())
    }

    pub fn finish(
        &mut self,
        input: &ShellState,
        server: &Server,
        rotation: Rotation,
        ui: &crate::shell_ui::ShellUi,
    ) {
        let Some(request) = self.pending.take() else {
            return;
        };
        let size = server.panel.unwrap().output_size;
        let focus = serde_json::json!({
            "task_id":input.wm.active().map(|t|t.id.0),
            "active":server.active.as_ref().and_then(crate::server::app_id),
            "keyboard":server.seat_handle.get_keyboard().unwrap().current_focus().as_ref().and_then(crate::server::app_id),
            "on_screen_keyboard":server.keyboard_up(),
            "contacts":self.fingers.iter().filter(|v|**v).count(),
            "client_contacts":server.client_contacts(),
            "pointer_down":self.pressed,
        });
        let view = match input.wm.view() {
            View::Home => "home",
            View::Application(_) => "application",
            View::Overview => "overview",
            View::Transition => "transition",
        };
        let state = if request.command.split_ascii_whitespace().next() == Some("tune") {
            let tuning = input.wm.lift.tuning;
            serde_json::Value::Object(
                crate::gesture::Tuning::PARAMETERS
                    .into_iter()
                    .map(|name| (name.to_owned(), serde_json::json!(tuning.value(name))))
                    .collect(),
            )
        } else if request
            .command
            .split_ascii_whitespace()
            .eq(["inspect", "gesture"])
        {
            let gesture = input.gesture();
            serde_json::json!({"state":gesture.phase(),"winner":gesture.winner().map(|g|g.name()),"active":gesture.candidates(false).collect::<Vec<_>>(), "retired":gesture.candidates(true).collect::<Vec<_>>()})
        } else if request
            .command
            .split_ascii_whitespace()
            .eq(["inspect", "textures"])
        {
            ui.texture_report()
        } else if request
            .command
            .split_ascii_whitespace()
            .eq(["inspect", "surfaces"])
        {
            let nodes = input
                .shown()
                .map(|s| s.describe_surfaces())
                .unwrap_or_default();
            serde_json::json!({"frame":frame_id(input),"nodes":nodes})
        } else if request
            .command
            .split_ascii_whitespace()
            .eq(["inspect", "scene"])
        {
            input
                .shown()
                .as_ref()
                .and_then(|shown| {
                    let mut scene = describe_scene(shown.shell.as_ref()?);
                    scene["frame"] = frame_id(input).into();
                    scene["single_root"] = shown.scanout_candidate().is_some().into();
                    // Scene eligibility only. KMS still validates the actual buffer.
                    scene["direct_candidate"] = crate::scene::Plan::build(shown)
                        .and_then(|p| p.direct(shown))
                        .is_some_and(|candidate| {
                            use smithay::reexports::wayland_server::Resource;
                            candidate.root().is_alive()
                        })
                        .into();
                    Some(scene)
                })
                .unwrap_or_default()
        } else if request
            .command
            .split_ascii_whitespace()
            .eq(["inspect", "lifecycle"])
        {
            input
                .apps
                .inspect(&input.wm, input.motion_time(Instant::now()))
        } else if request
            .command
            .split_ascii_whitespace()
            .eq(["inspect", "tasks"])
        {
            let tasks:Vec<_>=input.wm.tasks().iter().map(|task|{
                    match &task.content{
                        Content::Window(window,surface)=>serde_json::json!({
                            "id":task.id.0, "window_id":window.0, "app_id":crate::server::app_id(surface), "kind":"wayland"
                        }),
                        Content::Reopen(item)=>serde_json::json!({
                            "id":task.id.0,"window_id":null,"app_id":ui.apps[item.app.0].id,"kind":"reopen"
                        }),
                        Content::Settings=>serde_json::json!({
                            "id":task.id.0,"window_id":null,"app_id":crate::launcher::SETTINGS_ID,"kind":"settings"
                        })
                    }
                }).collect();
            serde_json::json!({"view":view,"active":focus["task_id"],"tasks":tasks})
        } else if request
            .command
            .split_ascii_whitespace()
            .eq(["inspect", "focus"])
        {
            focus
        } else {
            serde_json::json!({
                "width":size.w,"height":size.h,"scale":server.panel.unwrap().pixels_per_logical,"rotation":rotation.degrees(),
                "view":view,"focus":focus,"paused":!input.motion_running(),"tasks":input.wm.tasks().len(),
                "settings":input.settings_active(),"fullscreen":input.shown().is_some_and(|s| s.shell.as_ref().is_some_and(|f|f.immersive)),
                "rotation_mode":input.rotation_mode.encode(),
                "lift":input.wm.lift.progress,"row":input.wm.lift.row,"drawer":input.drawer.position,"shade":input.shade.position,
                "wayland_display":self.display, "frame":frame_id(input),
                "overlay":input.playground.as_ref().map(|p|p.overlay.name()),
                "display":if input.dark() {"dark"} else if input.dimmed {"dim"} else {"lit"},"covered":input.covered(),
                "recording":input.playground.as_ref().is_some_and(super::Playground::capturing)
            })
        };
        let _ = request.reply.send(Reply::Text(state.to_string()));
    }
}

/// Report only the snapshot acknowledged by the backend, in output pixels.
fn describe_scene(f: &crate::layout::ShellFrame) -> serde_json::Value {
    use serde_json::json;
    let bounds = |r: crate::panel::Rect| [r.loc.x, r.loc.y, r.size.w, r.size.h];
    let cards = f
        .placements
        .iter()
        .map(|card| {
            json!({
                "task":card.task.0,"bounds":bounds(card.bounds),
            })
        })
        .collect::<Vec<_>>();
    let controls = f
        .cards
        .sprites
        .iter()
        .zip(f.cards.owners)
        .enumerate()
        .filter_map(|(slot, (sprite, id))| {
            let (_, dst) = sprite.as_ref()?;
            Some(json!({"task":id?.0,"menu":slot==3,"bounds":bounds(*dst)}))
        })
        .collect::<Vec<_>>();
    json!({
        "output":[f.panel.output_size.w,f.panel.output_size.h],
        "work":bounds(f.work),"app":bounds(f.panel.app),
        "shade":bounds(f.shade),"drawer":bounds(f.drawer),
        "cards":cards,"controls":controls,
        "back":f.layers.iter().find_map(|layer|match layer{
            crate::system::Layer::Back {dest,armed,..}=>Some(json!({"bounds":bounds(dest),"armed":armed})), _=>None
        }),
        "volume":f.layers.volume().map(bounds),"banner":f.layers.iter().find_map(|l| match l {
            crate::system::Layer::Banner(_,r) => Some(bounds(r)), _ => None
        }),
        "notices":f.list.spots().into_iter().map(|(spot, mut r)| {
            r.loc += f.panel.app.loc;
            json!({"spot":format!("{spot:?}"),"bounds":bounds(r)})
        }).collect::<Vec<_>>(),
        "power":f.layers.power().map(|(_,cells)|cells.map(bounds)),
        "cover":f.cover.map(bounds),"pad":f.pad.map(|g|g.cells().map(bounds)),
        "media":f.media.map(|m|m.cells().map(bounds)),"media_line":f.media_line.map(|m| {
            let px = |dp: f64| (dp * f.atlas.scale).round() as i32;
            let (at, size) = (m.line.loc, m.line.size);
            [f.work.loc.x + px(at.x), f.work.loc.y + px(at.y), px(size.w), px(size.h)]
        }),
        "opening":f.opening.map(|v|bounds(v.card)),
    })
}

fn frame_id(input: &ShellState) -> Option<u64> {
    Some(input.frames.as_ref()?.borrow().shown_id()?.raw())
}

pub(crate) fn hit_test(
    input: &ShellState,
    server: &Server,
    x: &str,
    y: &str,
) -> Result<serde_json::Value> {
    use super::target::Target;
    let (x, y) = (x.parse::<u32>()?, y.parse::<u32>()?);
    let shown = input.shown().context("output not ready")?;
    let frame = shown.shell.as_ref().context("protected output")?;
    let pixel = (f64::from(x), f64::from(y)).into();
    let size = frame.panel.output_size;
    ensure!(x < size.w as u32 && y < size.h as u32, "outside output");
    let p = input.content(
        f64::from(x) / f64::from(size.w),
        f64::from(y) / f64::from(size.h),
    );
    let target = input.press_target(p);
    let mut name = target.name();
    let candidate = if matches!(
        target,
        Target::Client | Target::Layer { .. } | Target::Navigation { tap: true, .. }
    ) {
        server.input_at(pixel).and_then(|(coords,hit)| {
            if server.dismisses_popup(hit.as_ref().map(|(surface,_)|surface)) {
                name="popup-dismiss";
                return None;
            }
            let (surface,offset)=hit?;
            let local=coords.local(pixel)-offset;
            Some(serde_json::json!({"id":crate::snapshot::inspect::id(&surface),"local":[local.x,local.y]}))
        })
    } else {
        None
    };
    Ok(serde_json::json!({
        "frame":frame_id(input),"pixel":[x,y],"target":name,"candidate":candidate,
        "card":frame.card_at(p).map(|id|id.0)
    }))
}

#[cfg(test)]
#[test]
fn closing_the_control_socket_does_not_cancel_an_accepted_quit() {
    let (sender, receiver) = channel::channel();
    drop(receiver);
    for early_close in [true, false] {
        let (mut client, mut server) = UnixStream::pair().unwrap();
        client.write_all(b"quit\n").unwrap();
        if early_close {
            client.shutdown(std::net::Shutdown::Both).unwrap();
        }
        // The socket thread can finish even without another main-loop iteration.
        assert!(serve(&mut server, &sender).unwrap());
        if !early_close {
            let mut ack = [0; 3];
            client.read_exact(&mut ack).unwrap();
            assert_eq!(&ack, b"{}\n");
        }
    }
}
