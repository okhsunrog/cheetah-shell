//! Linear and compressed scanout on the panel. Needs the screen for itself:
//! stop the shell first.
//!   scanout check         same pictures through both, hardware checksums compared
//!   scanout pace MOD SEC  120 frames per second from one kind of buffer
use anyhow::{Context, Result, bail, ensure};
use ash::vk;
use cheetah_vulkan_bench::{
    H, Push, Rec, SCREEN, W,
    gpu::{COLOR, Gpu, Image, PipelineSpec, TARGET},
    output::{LINEAR, Scanout, Screen, afbc},
    spirv, upload,
};
use std::{
    fs,
    io::Read,
    os::{fd::OwnedFd, unix::fs::OpenOptionsExt},
    time::Instant,
};
use vk::ImageLayout as L;

struct Draw {
    gpu: Gpu,
    pipeline: vk::Pipeline,
    blend: vk::Pipeline,
    pattern: vk::Pipeline,
    pictures: Vec<Image>,
    cmd: vk::CommandBuffer,
    fence: vk::Fence,
    done: vk::Semaphore,
    queries: vk::QueryPool,
}

impl Draw {
    fn new() -> Result<Self> {
        let gpu = Gpu::new()?;
        let size = (TARGET.width, TARGET.height);
        let pictures = [5, 77, 901]
            .into_iter()
            .map(|seed| upload(&gpu, size, seed, false))
            .collect::<Result<_>>()?;
        let make = |name, fragment: &[u8], blend| {
            gpu.pipeline(&PipelineSpec {
                name,
                vertex: spirv!("quad.vert"),
                fragment,
                features: None,
                blend,
                depth: None,
            })
        };
        let plain: &[u8] = spirv!("plain16.frag");
        let pipeline = make("plain", plain, false)?;
        let blend = make("blended", plain, true)?;
        let pattern = make("pattern", spirv!("pattern.frag"), false)?;
        let info = vk::CommandBufferAllocateInfo::default()
            .command_pool(gpu.pool)
            .command_buffer_count(1);
        unsafe {
            let cmd = gpu.dev.allocate_command_buffers(&info)?[0];
            let fence = gpu
                .dev
                .create_fence(&vk::FenceCreateInfo::default(), None)?;
            let queries = gpu.dev.create_query_pool(
                &vk::QueryPoolCreateInfo::default()
                    .query_type(vk::QueryType::TIMESTAMP)
                    .query_count(2),
                None,
            )?;
            Ok(Self {
                done: gpu.exportable_semaphore()?,
                gpu,
                pipeline,
                blend,
                pattern,
                pictures,
                cmd,
                fence,
                queries,
            })
        }
    }

    /// Two pictures that slide with `step`; the second is scaled down.
    fn frame(&self, target: &Scanout, step: u32) -> Result<OwnedFd> {
        self.record(target, |r| {
            let mut back = Push::new(SCREEN);
            back.uv = [step as f32 * 7.0 / W, 0.0, 0.5, 0.5];
            r.draw(self.pipeline, Some(&self.pictures[0]), back.bytes());
            let y = 300.0 + (step % 200) as f32 * 5.0;
            let card = Push::new([220.0, y, 1000.0, 1000.0 * H / W * 0.6]);
            let picture = &self.pictures[1 + step as usize % 2];
            r.draw(self.blend, Some(picture), card.bytes());
        })
    }

    fn pattern(&self, target: &Scanout, kind: u32, rgb: [f32; 3]) -> Result<OwnedFd> {
        self.record(target, |r| {
            let mut p = Push::new(SCREEN);
            p.flags = kind;
            p.tint = [rgb[0], rgb[1], rgb[2], 1.0];
            r.draw(self.pattern, None, p.bytes());
        })
    }

    fn record(&self, target: &Scanout, draw: impl FnOnce(&Rec)) -> Result<OwnedFd> {
        let gpu = &self.gpu;
        let r = Rec {
            gpu,
            cmd: self.cmd,
            odd: false,
        };
        unsafe {
            let dev = &gpu.dev;
            dev.begin_command_buffer(self.cmd, &vk::CommandBufferBeginInfo::default())?;
            dev.cmd_reset_query_pool(self.cmd, self.queries, 0, 2);
            dev.cmd_write_timestamp2(
                self.cmd,
                vk::PipelineStageFlags2::TOP_OF_PIPE,
                self.queries,
                0,
            );
            r.barrier(&target.image, L::UNDEFINED, L::COLOR_ATTACHMENT_OPTIMAL);
            r.begin(&target.image, vk::AttachmentLoadOp::DONT_CARE, None);
            draw(&r);
            r.end();
            dev.cmd_write_timestamp2(
                self.cmd,
                vk::PipelineStageFlags2::ALL_COMMANDS,
                self.queries,
                1,
            );
            dev.end_command_buffer(self.cmd)?;
            let (cmds, done) = ([self.cmd], [self.done]);
            dev.queue_submit(
                gpu.queue,
                &[vk::SubmitInfo::default()
                    .command_buffers(&cmds)
                    .signal_semaphores(&done)],
                self.fence,
            )?;
        }
        gpu.sync_file(self.done)
    }

    fn finish(&self) -> Result<f64> {
        unsafe {
            let dev = &self.gpu.dev;
            dev.wait_for_fences(&[self.fence], true, 1_000_000_000)?;
            dev.reset_fences(&[self.fence])?;
            let mut stamps = [0u64; 2];
            dev.get_query_pool_results(
                self.queries,
                0,
                &mut stamps,
                vk::QueryResultFlags::TYPE_64,
            )?;
            Ok((stamps[1] - stamps[0]) as f64 * self.gpu.period / 1e6)
        }
    }
}

const STATS: &str = "/sys/bus/platform/devices/1c240000.display-controller/stats";
fn stat(name: &str) -> Result<u64> {
    let text = fs::read_to_string(STATS)?;
    let line = text
        .lines()
        .find_map(|l| l.strip_prefix(name)?.strip_prefix(' '))
        .with_context(|| format!("no {name}"))?;
    Ok(match line.strip_prefix("0x") {
        Some(hex) => u64::from_str_radix(hex, 16)?,
        None => line.parse()?,
    })
}

fn main() -> Result<()> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let card = std::env::var("CARD").unwrap_or("/dev/dri/card2".into());
    let screen = Screen::open(&card, 120)?;
    let draw = Draw::new()?;
    match args.first().map(String::as_str) {
        Some("check") => check(&screen, &draw),
        Some("colors") => colors(&screen, &draw),
        Some("hold") => hold(&screen, &draw, &args[1..]),
        Some("poke") => poke(&screen, &draw, &args[1..]),
        Some("pace") => {
            let modifier = match args.get(1).map(String::as_str) {
                Some("linear") => LINEAR,
                Some("afbc") => afbc(false),
                _ => bail!("linear or afbc"),
            };
            pace(
                &screen,
                &draw,
                modifier,
                args.get(2).map_or(Ok(5), |s| s.parse())?,
            )
        }
        _ => bail!("check or pace"),
    }
}

/// The display controller's checksum of what it sends to the panel.
struct Crc(std::path::PathBuf);

impl Crc {
    fn find() -> Result<Self> {
        let dir = fs::read_dir("/sys/kernel/debug/dri")?
            .filter_map(|e| Some(e.ok()?.path().join("crtc-0/crc")))
            .find(|p| p.join("control").exists())
            .context("the driver has no frame checksums")?;
        fs::write(dir.join("control"), "auto")?;
        Ok(Self(dir))
    }

    /// The checksums of the picture `show` puts on the screen, in all four
    /// phases of the display's dithering: a sample takes three frames.
    fn of(&self, show: impl Fn() -> Result<()>) -> Result<Vec<String>> {
        let mut all = (0..4)
            .map(|_| self.one(&show))
            .collect::<Result<Vec<_>>>()?;
        all.sort();
        Ok(all)
    }

    fn one(&self, show: impl Fn() -> Result<()>) -> Result<String> {
        show()?;
        std::thread::sleep(std::time::Duration::from_millis(9));
        // The counter runs once after it is started, so open the file anew.
        let mut data = fs::OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NONBLOCK)
            .open(self.0.join("data"))?;
        show()?;
        show()?;
        std::thread::sleep(std::time::Duration::from_millis(12));
        // The file gives one line to a read, with a zero at its end.
        let (mut line, mut last) = ([0; 256], None);
        while let Ok(n) = data.read(&mut line) {
            if n == 0 {
                break;
            }
            let text = String::from_utf8_lossy(&line[..n]);
            last = Some(text.trim_matches(['\0', '\n']).to_owned());
        }
        let last = last.context("no checksum")?;
        Ok(last.split_once(' ').context("short line")?.1.to_owned())
    }
}

fn check(screen: &Screen, draw: &Draw) -> Result<()> {
    let kinds = [("linear", LINEAR), ("afbc", afbc(false))];
    let buffers = kinds
        .iter()
        .map(|(name, m)| {
            Ok((
                *name,
                screen
                    .buffer(&draw.gpu, *m)
                    .with_context(|| name.to_string())?,
            ))
        })
        .collect::<Result<Vec<_>>>()?;
    let show = |buffer: &Scanout, step: u32, modeset| -> Result<()> {
        // Every fourth picture is noise, which does not compress.
        let fence = match step % 4 {
            3 => draw.pattern(buffer, 4, [1.0, 0.7 - step as f32 / 60.0, 0.5])?,
            _ => draw.frame(buffer, step * 9)?,
        };
        screen.show(buffer, Some(fence), modeset)?;
        screen.flipped()?;
        draw.finish()?;
        Ok(())
    };
    show(&buffers[0].1, 0, true)?;
    let crc = Crc::find()?;
    let sum = |buffer: &Scanout, step| crc.of(|| show(buffer, step, false));
    let mut errors = [0; 2];
    let mut bad = [0; 2];
    for step in 0..16 {
        let sums = buffers
            .iter()
            .enumerate()
            .map(|(i, (_, b))| {
                let before = stat("afbc_errors")?;
                let sum = sum(b, step)?;
                errors[i] += stat("afbc_errors")? - before;
                Ok(sum)
            })
            .collect::<Result<Vec<_>>>()?;
        for (i, s) in sums.iter().enumerate() {
            bad[i] += usize::from(*s != sums[0]);
        }
        if step < 4 {
            println!("picture {step}: {sums:?}");
        }
    }
    let again = sum(&buffers[0].1, 0)?;
    println!("picture 0 again: {again:?}");
    for (i, (name, _)) in kinds.iter().enumerate() {
        println!(
            "{name:<9} {} of 16 pictures differ from linear, {} decoder errors",
            bad[i], errors[i]
        );
    }
    ensure!(bad == [0; 2] && errors == [0; 2], "the pictures differ");
    Ok(())
}

/// Leaves four bars on the screen for a camera: white, red, orange, grey steps.
fn hold(screen: &Screen, draw: &Draw, args: &[String]) -> Result<()> {
    let modifier = match args.first().map(String::as_str) {
        Some("linear") => LINEAR,
        Some("afbc") => afbc(false),
        _ => bail!("linear or afbc, then seconds"),
    };
    let buffer = screen.buffer(&draw.gpu, modifier)?;
    for modeset in [true, false, false] {
        let fence = draw.pattern(&buffer, 5, [1.0; 3])?;
        screen.show(&buffer, Some(fence), modeset)?;
        screen.flipped()?;
        draw.finish()?;
    }
    println!("showing");
    std::thread::sleep(std::time::Duration::from_secs(
        args.get(1).map_or(Ok(5), |s| s.parse())?,
    ));
    println!("decoder errors {}", stat("afbc_errors")?);
    Ok(())
}

/// Tries register values on compressed pictures: OFFSET=VALUE[,OFFSET=VALUE].
/// Needs a debug module with /sys/kernel/debug/dpoke.
fn poke(screen: &Screen, draw: &Draw, sets: &[String]) -> Result<()> {
    const POKE: &str = "/sys/kernel/debug/dpoke";
    let linear = screen.buffer(&draw.gpu, LINEAR)?;
    let kinds = [
        ("afbc", screen.buffer(&draw.gpu, afbc(false))?),
        ("afbc-ytr", screen.buffer(&draw.gpu, afbc(true))?),
    ];
    let show = |b: &Scanout, kind: u32| -> Result<()> {
        let rgb = [[1.0; 3], [1.0, 0.0, 0.0], [1.0, 0.5, 0.25]][kind as usize % 3];
        let fence = match kind {
            0..3 => draw.pattern(b, 0, rgb)?,
            3..6 => draw.pattern(b, 1, rgb)?,
            6..9 => draw.pattern(b, 2, rgb)?,
            _ => draw.frame(b, kind)?,
        };
        screen.show(b, Some(fence), false)?;
        screen.flipped()?;
        draw.finish()?;
        Ok(())
    };
    let fence = draw.pattern(&linear, 0, [0.5; 3])?;
    screen.show(&linear, Some(fence), true)?;
    screen.flipped()?;
    draw.finish()?;
    let crc = Crc::find()?;
    let wanted = (0..11)
        .map(|k| crc.of(|| show(&linear, k)))
        .collect::<Result<Vec<_>>>()?;
    for set in sets {
        for (name, buffer) in &kinds {
            // The driver writes the format on the first compressed flip only,
            // so what is poked after it stays.
            show(buffer, 0)?;
            for one in set.split(',').filter(|s| s.contains('=')) {
                fs::write(POKE, one.replace('=', " "))?;
            }
            let before = stat("afbc_errors")?;
            let good: String = (0..11)
                .map(|k| {
                    Ok(if crc.of(|| show(buffer, k))? == wanted[k as usize] {
                        '+'
                    } else {
                        '.'
                    })
                })
                .collect::<Result<_>>()?;
            println!(
                "{set:<28} {name:<9} {good} errors {}",
                stat("afbc_errors")? - before
            );
            show(&linear, 0)?;
        }
    }
    Ok(())
}

/// Which linear picture a compressed one looks like.
fn colors(screen: &Screen, draw: &Draw) -> Result<()> {
    let linear = screen.buffer(&draw.gpu, LINEAR)?;
    let packed = screen.buffer(&draw.gpu, afbc(false))?;
    let fence = draw.pattern(&linear, 0, [0.5; 3])?;
    screen.show(&linear, Some(fence), true)?;
    screen.flipped()?;
    draw.finish()?;
    let crc = Crc::find()?;
    let palette = [
        ("black", [0.0, 0.0, 0.0]),
        ("white", [1.0, 1.0, 1.0]),
        ("red", [1.0, 0.0, 0.0]),
        ("green", [0.0, 1.0, 0.0]),
        ("blue", [0.0, 0.0, 1.0]),
        ("orange", [1.0, 0.5, 0.25]),
        ("teal", [0.25, 0.5, 1.0]),
    ];
    for kind in 0..5 {
        let sum = |b: &Scanout, rgb| {
            crc.of(|| {
                let fence = draw.pattern(b, kind, rgb)?;
                screen.show(b, Some(fence), false)?;
                screen.flipped()?;
                draw.finish()?;
                Ok(())
            })
        };
        let table = palette
            .iter()
            .map(|(name, rgb)| Ok((*name, sum(&linear, *rgb)?)))
            .collect::<Result<Vec<_>>>()?;
        for (name, rgb) in palette {
            let got = sum(&packed, rgb)?;
            let same: Vec<_> = table.iter().filter(|t| t.1 == got).map(|t| t.0).collect();
            println!("pattern {kind}: compressed {name:<7} looks like {same:?}");
        }
    }
    println!("decoder errors {}", stat("afbc_errors")?);
    Ok(())
}

fn pace(screen: &Screen, draw: &Draw, modifier: u64, seconds: u32) -> Result<()> {
    let buffers = (0..3)
        .map(|_| screen.buffer(&draw.gpu, modifier))
        .collect::<Result<Vec<_>>>()?;
    let mut gpu = Vec::new();
    let mut counters = None;
    let start = Instant::now();
    let mut step = 0;
    while start.elapsed().as_secs() < u64::from(seconds) {
        let buffer = &buffers[step as usize % 3];
        let fence = draw.frame(buffer, step)?;
        screen.show(buffer, Some(fence), step == 0)?;
        screen.flipped()?;
        gpu.push(draw.finish()?);
        if step == 10 {
            counters = Some((stat("flips")?, stat("hw_te_cnt")? & 0xffff));
        }
        step += 1;
    }
    let (flips, te) = counters.context("too short")?;
    let (flips, te) = (
        stat("flips")? - flips,
        ((stat("hw_te_cnt")? & 0xffff) + 0x10000 - te) & 0xffff,
    );
    gpu.sort_by(f64::total_cmp);
    println!(
        "{modifier:#x}: {flips} flips in {te} refreshes, gpu median {:.2} p95 {:.2} ms, underruns {}, decoder errors {}",
        gpu[gpu.len() / 2],
        gpu[gpu.len() * 95 / 100],
        stat("underruns")?,
        stat("afbc_errors")?
    );
    let _ = COLOR;
    Ok(())
}
