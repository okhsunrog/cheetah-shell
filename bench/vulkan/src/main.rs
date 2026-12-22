//! What each way of drawing a compositor frame costs the GPU of the phone.
//! Every case renders one 1440x3120 frame offscreen, one frame in flight.
mod gpu;
use anyhow::{Result, ensure};
use ash::vk;
use gpu::{COLOR, Gpu, Image, PipelineSpec, TARGET, color_range};
use std::time::Instant;

macro_rules! spirv {
    ($name:literal) => {
        include_bytes!(concat!(env!("OUT_DIR"), "/", $name, ".spv"))
    };
}
macro_rules! stock {
    ($name:literal) => {
        include_bytes!(concat!(
            "../../../.deps/vulkan-renderer/src/shaders/",
            $name,
            ".spv"
        ))
    };
}

const W: f32 = TARGET.width as f32;
const H: f32 = TARGET.height as f32;
const ROUND: u32 = 1;

type Rect = [f32; 4];
const SCREEN: Rect = [0.0, 0.0, W, H];
const CARD: Rect = [220.0, 380.0, 1000.0, 2166.0];
const NEXT: Rect = [-820.0, 380.0, 1000.0, 2166.0];
const TEXT: Rect = [0.0, 2760.0, W, 300.0];
const RADIUS: f32 = 90.0;

#[repr(C)]
#[derive(Clone, Copy)]
struct Push {
    rect: Rect,
    uv: Rect,
    tint: Rect,
    shape: Rect,
    radius: f32,
    alpha: f32,
    flags: u32,
    saturation: f32,
    target: [f32; 2],
    texel: [f32; 2],
}

impl Push {
    fn new(rect: Rect) -> Self {
        Self {
            rect,
            uv: [0.0, 0.0, 1.0, 1.0],
            tint: [1.0; 4],
            shape: [
                rect[0] + rect[2] / 2.0,
                rect[1] + rect[3] / 2.0,
                rect[2] / 2.0,
                rect[3] / 2.0,
            ],
            radius: 0.0,
            alpha: 1.0,
            flags: 0,
            saturation: 1.0,
            target: [W, H],
            texel: [0.0; 2],
        }
    }
    /// A piece of the same picture, with the same rounded outline.
    fn part(self, rect: Rect) -> Self {
        let [x, y, w, h] = self.rect;
        let uv = [
            (rect[0] - x) / w,
            (rect[1] - y) / h,
            rect[2] / w,
            rect[3] / h,
        ];
        Self { rect, uv, ..self }
    }
    fn rounded(self) -> Self {
        Self {
            radius: RADIUS,
            flags: ROUND,
            ..self
        }
    }
    fn bytes(&self) -> &[u8] {
        unsafe { std::slice::from_raw_parts((self as *const Self).cast(), size_of::<Self>()) }
    }
    /// The same quad in the layout smithay-renderer-vulkan's shader reads.
    fn stock(&self) -> [u8; 236] {
        let mut f = [0f32; 59];
        let [x, y, w, h] = self.rect;
        f[0] = 2.0 * w / W;
        f[5] = 2.0 * h / H;
        f[10] = 1.0;
        f[12] = 2.0 * x / W - 1.0;
        f[13] = 2.0 * y / H - 1.0;
        f[15] = 1.0;
        f[16..20].copy_from_slice(&[
            self.uv[0],
            self.uv[1],
            self.uv[0] + self.uv[2],
            self.uv[1] + self.uv[3],
        ]);
        f[20..24].copy_from_slice(&self.tint);
        f[24] = self.alpha;
        f[25] = self.radius;
        f[26..28].copy_from_slice(&[w, h]);
        f[49] = 1.0;
        f[50..52].copy_from_slice(&[W, H]);
        unsafe { std::mem::transmute(f) }
    }
}

struct Rec<'a> {
    gpu: &'a Gpu,
    cmd: vk::CommandBuffer,
    odd: bool,
}

impl Rec<'_> {
    fn barrier(&self, image: &Image, from: vk::ImageLayout, to: vk::ImageLayout) {
        use vk::{AccessFlags2 as A, ImageLayout as L, PipelineStageFlags2 as S};
        let side = |layout| match layout {
            L::COLOR_ATTACHMENT_OPTIMAL => (
                S::COLOR_ATTACHMENT_OUTPUT,
                A::COLOR_ATTACHMENT_WRITE | A::COLOR_ATTACHMENT_READ,
            ),
            L::SHADER_READ_ONLY_OPTIMAL => (
                S::FRAGMENT_SHADER | S::COMPUTE_SHADER,
                A::SHADER_SAMPLED_READ,
            ),
            L::GENERAL => (S::COMPUTE_SHADER, A::SHADER_STORAGE_WRITE),
            L::TRANSFER_SRC_OPTIMAL => (S::ALL_TRANSFER, A::TRANSFER_READ),
            L::TRANSFER_DST_OPTIMAL => (S::ALL_TRANSFER, A::TRANSFER_WRITE),
            _ => (S::NONE, A::NONE),
        };
        let ((src, src_access), (dst, dst_access)) = (side(from), side(to));
        let barriers = [vk::ImageMemoryBarrier2::default()
            .src_stage_mask(src)
            .src_access_mask(src_access)
            .dst_stage_mask(dst)
            .dst_access_mask(dst_access)
            .old_layout(from)
            .new_layout(to)
            .image(image.image)
            .subresource_range(color_range())];
        let info = vk::DependencyInfo::default().image_memory_barriers(&barriers);
        unsafe { self.gpu.dev.cmd_pipeline_barrier2(self.cmd, &info) };
    }

    fn begin(&self, target: &Image, load: vk::AttachmentLoadOp, depth: Option<&Image>) {
        let color = [vk::RenderingAttachmentInfo::default()
            .image_view(target.view)
            .image_layout(vk::ImageLayout::COLOR_ATTACHMENT_OPTIMAL)
            .load_op(load)
            .store_op(vk::AttachmentStoreOp::STORE)
            .clear_value(vk::ClearValue {
                color: vk::ClearColorValue {
                    float32: [0.06, 0.1, 0.13, 1.0],
                },
            })];
        let area = vk::Rect2D {
            offset: vk::Offset2D::default(),
            extent: target.extent,
        };
        let mut info = vk::RenderingInfo::default()
            .render_area(area)
            .layer_count(1)
            .color_attachments(&color);
        let depth = depth.map(|d| {
            vk::RenderingAttachmentInfo::default()
                .image_view(d.view)
                .image_layout(vk::ImageLayout::DEPTH_ATTACHMENT_OPTIMAL)
                .load_op(vk::AttachmentLoadOp::CLEAR)
                .store_op(vk::AttachmentStoreOp::DONT_CARE)
                .clear_value(vk::ClearValue {
                    depth_stencil: vk::ClearDepthStencilValue {
                        depth: 1.0,
                        stencil: 0,
                    },
                })
        });
        if let Some(depth) = &depth {
            info = info.depth_attachment(depth);
        }
        let viewport = vk::Viewport {
            width: target.extent.width as f32,
            height: target.extent.height as f32,
            max_depth: 1.0,
            ..Default::default()
        };
        unsafe {
            self.gpu.dev.cmd_begin_rendering(self.cmd, &info);
            self.gpu.dev.cmd_set_viewport(self.cmd, 0, &[viewport]);
            self.gpu.dev.cmd_set_scissor(self.cmd, 0, &[area]);
        }
    }

    fn end(&self) {
        unsafe { self.gpu.dev.cmd_end_rendering(self.cmd) }
    }

    fn bind(&self, point: vk::PipelineBindPoint, tex: &Image, storage: Option<&Image>) {
        let tex = tex.twin.as_deref().filter(|_| self.odd).unwrap_or(tex);
        let sampled = [vk::DescriptorImageInfo {
            sampler: self.gpu.sampler,
            image_view: tex.view,
            image_layout: vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL,
        }];
        let mut writes = vec![
            vk::WriteDescriptorSet::default()
                .dst_binding(0)
                .descriptor_type(vk::DescriptorType::COMBINED_IMAGE_SAMPLER)
                .image_info(&sampled),
        ];
        let written = storage.map(|s| {
            [vk::DescriptorImageInfo {
                image_view: s.view,
                image_layout: vk::ImageLayout::GENERAL,
                ..Default::default()
            }]
        });
        if let Some(written) = &written {
            writes.push(
                vk::WriteDescriptorSet::default()
                    .dst_binding(1)
                    .descriptor_type(vk::DescriptorType::STORAGE_IMAGE)
                    .image_info(written),
            );
        }
        unsafe {
            self.gpu
                .push
                .cmd_push_descriptor_set(self.cmd, point, self.gpu.layout, 0, &writes)
        };
    }

    fn push(&self, bytes: &[u8]) {
        let stages = vk::ShaderStageFlags::VERTEX
            | vk::ShaderStageFlags::FRAGMENT
            | vk::ShaderStageFlags::COMPUTE;
        unsafe {
            self.gpu
                .dev
                .cmd_push_constants(self.cmd, self.gpu.layout, stages, 0, bytes)
        };
    }

    fn draw(&self, pipeline: vk::Pipeline, tex: Option<&Image>, bytes: &[u8]) {
        if let Some(tex) = tex {
            self.bind(vk::PipelineBindPoint::GRAPHICS, tex, None);
        }
        self.push(bytes);
        unsafe {
            self.gpu
                .dev
                .cmd_bind_pipeline(self.cmd, vk::PipelineBindPoint::GRAPHICS, pipeline);
            self.gpu.dev.cmd_draw(self.cmd, 4, 1, 0, 0);
        }
    }
}

/// Something like an interface: flat blocks with lines of small detail.
fn picture((width, height): (u32, u32), seed: u32, transparent: bool) -> Vec<u8> {
    let mut out = Vec::with_capacity((width * height * 4) as usize);
    for y in 0..height {
        for x in 0..width {
            let block = (x / 96).wrapping_mul(73) ^ (y / 96).wrapping_mul(151) ^ seed;
            let glyph = (y / 24) % 3 == 1
                && !block.is_multiple_of(4)
                && ((x.wrapping_mul(2654435761) ^ (y / 2)) >> 29) < 3;
            let shade = |i: u32| {
                if glyph {
                    30
                } else {
                    120 + (block.wrapping_mul(i) % 90) as u8
                }
            };
            match transparent && !glyph {
                true => out.extend([0; 4]),
                false => out.extend([shade(7), shade(11), shade(13), 255]),
            }
        }
    }
    out
}

struct Sample {
    gpu: f64,
    /// CPU time to record and submit.
    cpu: f64,
    /// From the first command to the wake-up after the fence.
    wall: f64,
}

fn main() -> Result<()> {
    let filter: Vec<String> = std::env::args().skip(1).collect();
    let rounds: usize = std::env::var("ROUNDS")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(3);
    let gpu = &Gpu::new()?;
    use vk::ImageLayout as L;
    use vk::ImageUsageFlags as U;

    let sampled = U::SAMPLED | U::TRANSFER_DST;
    let screen = (TARGET.width, TARGET.height);
    let upload_one = |size: (u32, u32), seed, transparent| -> Result<Image> {
        let image = gpu.image(size, COLOR, sampled, vk::ImageTiling::OPTIMAL, true)?;
        let pixels = picture(size, seed, transparent);
        let (buffer, data) = gpu.buffer(pixels.len())?;
        unsafe { data.copy_from_nonoverlapping(pixels.as_ptr(), pixels.len()) };
        gpu.once(|cmd| {
            let rec = Rec {
                gpu,
                cmd,
                odd: false,
            };
            rec.barrier(&image, L::UNDEFINED, L::TRANSFER_DST_OPTIMAL);
            let copy = [vk::BufferImageCopy::default()
                .image_extent(image.extent.into())
                .image_subresource(
                    vk::ImageSubresourceLayers::default()
                        .aspect_mask(vk::ImageAspectFlags::COLOR)
                        .layer_count(1),
                )];
            unsafe {
                gpu.dev.cmd_copy_buffer_to_image(
                    cmd,
                    buffer,
                    image.image,
                    L::TRANSFER_DST_OPTIMAL,
                    &copy,
                )
            };
            rec.barrier(&image, L::TRANSFER_DST_OPTIMAL, L::SHADER_READ_ONLY_OPTIMAL);
        })?;
        Ok(image)
    };
    let upload = |size, seed, transparent| -> Result<Image> {
        let twin = Some(Box::new(upload_one(size, seed + 4096, transparent)?));
        Ok(Image {
            twin,
            ..upload_one(size, seed, transparent)?
        })
    };
    let wallpaper = &upload(screen, 5, false)?;
    let client = &upload(screen, 77, false)?;
    let other = &upload(screen, 901, false)?;
    let text = &upload((1440, 300), 3, true)?;
    let small = &upload((720, 1560), 12, false)?;

    let color = U::COLOR_ATTACHMENT | U::SAMPLED | U::TRANSFER_SRC;
    let target = &gpu.image(screen, COLOR, color, vk::ImageTiling::OPTIMAL, true)?;
    let tiled = &gpu.image(screen, COLOR, color, vk::ImageTiling::OPTIMAL, false)?;
    let linear = &gpu.image(screen, COLOR, color, vk::ImageTiling::LINEAR, false)?;
    let depth = &gpu.image(
        screen,
        vk::Format::D16_UNORM,
        U::DEPTH_STENCIL_ATTACHMENT,
        vk::ImageTiling::OPTIMAL,
        true,
    )?;
    let quarter = (TARGET.width / 4, TARGET.height / 4);
    let level = |usage| gpu.image(quarter, COLOR, usage, vk::ImageTiling::OPTIMAL, true);
    let (small_a, small_b) = (&level(color)?, &level(color)?);
    let stored = &level(U::STORAGE | U::SAMPLED)?;
    let strip = &gpu.image((540, 1), COLOR, sampled, vk::ImageTiling::OPTIMAL, true)?;
    for (name, image) in [
        ("client", client),
        ("target", target),
        ("tiled", tiled),
        ("linear", linear),
    ] {
        println!("# image {name}: compression {}", image.compression);
    }
    gpu.once(|cmd| {
        let to = vk::ImageLayout::DEPTH_ATTACHMENT_OPTIMAL;
        let barrier = [vk::ImageMemoryBarrier2::default()
            .dst_stage_mask(vk::PipelineStageFlags2::ALL_COMMANDS)
            .dst_access_mask(vk::AccessFlags2::MEMORY_WRITE)
            .new_layout(to)
            .image(depth.image)
            .subresource_range(gpu::range(vk::ImageAspectFlags::DEPTH))];
        unsafe {
            gpu.dev.cmd_pipeline_barrier2(
                cmd,
                &vk::DependencyInfo::default().image_memory_barriers(&barrier),
            )
        };
    })?;

    let vertex: &[u8] = spirv!("quad.vert");
    let make = |name, fragment: &[u8], features, blend, depth| {
        gpu.pipeline(&PipelineSpec {
            name,
            vertex,
            fragment,
            features,
            blend,
            depth,
        })
    };
    let layer: &[u8] = spirv!("layer.frag");
    let plain: &[u8] = spirv!("plain16.frag");
    let stock = gpu.pipeline(&PipelineSpec {
        name: "stock",
        vertex: stock!("quad.vert"),
        fragment: stock!("quad.frag"),
        features: None,
        blend: true,
        depth: None,
    })?;
    let dynamic = make("layer, every branch", layer, None, true, None)?;
    let round = make("layer, rounding only", layer, Some(ROUND), true, None)?;
    let bare = make("layer, nothing", layer, Some(0), true, None)?;
    let plain32 = make("plain highp", spirv!("plain32.frag"), None, true, None)?;
    let plain16 = make("plain mediump", plain, None, true, None)?;
    let opaque = make("plain, opaque", plain, None, false, None)?;
    let front = make("plain, depth 0.1", plain, None, false, Some(0.1))?;
    let middle = make("plain, depth 0.5", plain, None, false, Some(0.5))?;
    let back = make("plain, depth 0.9", plain, None, false, Some(0.9))?;
    let handle_tex = make(
        "handle, copied row",
        spirv!("handle_tex.frag"),
        None,
        true,
        None,
    )?;
    let handle_tile = make(
        "handle, tile read",
        spirv!("handle_tile.frag"),
        None,
        false,
        None,
    )?;
    let down = make("blur, downsample", spirv!("down.frag"), None, false, None)?;
    let gauss = make("blur, one axis", spirv!("gauss.frag"), None, false, None)?;
    let compute = gpu.compute("blur, compute", spirv!("blur.comp"))?;

    let (clear, keep, any) = (
        vk::AttachmentLoadOp::CLEAR,
        vk::AttachmentLoadOp::LOAD,
        vk::AttachmentLoadOp::DONT_CARE,
    );
    let full = Push::new(SCREEN);
    let to_draw =
        |r: &Rec, image: &Image| r.barrier(image, L::UNDEFINED, L::COLOR_ATTACHMENT_OPTIMAL);
    // The two moving cards of bench/composition, at the middle of their path.
    let cards = |r: &Rec, draw: &dyn Fn(&Rec, Push)| {
        to_draw(r, target);
        r.begin(target, clear, None);
        for x in [245.0, 1215.0] {
            draw(r, Push::new([x, 530.0, 950.0, 2058.0]));
        }
        r.end();
    };
    let single = |r: &Rec, into: &Image, load, draw: &dyn Fn(&Rec)| {
        let from = if load == keep {
            L::COLOR_ATTACHMENT_OPTIMAL
        } else {
            L::UNDEFINED
        };
        r.barrier(into, from, L::COLOR_ATTACHMENT_OPTIMAL);
        r.begin(into, load, None);
        draw(r);
        r.end();
    };
    // Overview: wallpaper, two rounded cards, a transparent text layer.
    let middle_of = |[x, y, w, h]: Rect| [x, y + RADIUS, w, h - 2.0 * RADIUS];
    let ends_of = |[x, y, w, h]: Rect| [[x, y, w, RADIUS], [x, y + h - RADIUS, w, RADIUS]];
    let split_cards = |r: &Rec, inside: vk::Pipeline| {
        for (rect, tex) in [(CARD, client), (NEXT, other)] {
            r.draw(
                inside,
                Some(tex),
                Push::new(rect).part(middle_of(rect)).bytes(),
            );
        }
    };
    let rounded_ends = |r: &Rec| {
        for (rect, tex) in [(CARD, client), (NEXT, other)] {
            for end in ends_of(rect) {
                r.draw(
                    round,
                    Some(tex),
                    Push::new(rect).rounded().part(end).bytes(),
                );
            }
        }
        r.draw(plain16, Some(text), Push::new(TEXT).bytes());
    };
    let fragment_blur = |r: &Rec, source: &Image| {
        let mut p = Push::new([0.0, 0.0, quarter.0 as f32, quarter.1 as f32]);
        p.target = [quarter.0 as f32, quarter.1 as f32];
        for (from, into, pipeline, texel) in [
            (source, small_a, down, [1.0 / W, 1.0 / H]),
            (small_a, small_b, gauss, [1.0 / p.target[0], 0.0]),
            (small_b, small_a, gauss, [0.0, 1.0 / p.target[1]]),
        ] {
            to_draw(r, into);
            r.begin(into, any, None);
            r.draw(pipeline, Some(from), Push { texel, ..p }.bytes());
            r.end();
            r.barrier(
                into,
                L::COLOR_ATTACHMENT_OPTIMAL,
                L::SHADER_READ_ONLY_OPTIMAL,
            );
        }
    };
    let compute_blur = |r: &Rec, source: &Image| {
        let mut p = Push::new([0.0, 0.0, quarter.0 as f32, quarter.1 as f32]);
        p.texel = [1.0 / W, 1.0 / H];
        r.barrier(stored, L::UNDEFINED, L::GENERAL);
        r.bind(vk::PipelineBindPoint::COMPUTE, source, Some(stored));
        r.push(p.bytes());
        unsafe {
            gpu.dev
                .cmd_bind_pipeline(r.cmd, vk::PipelineBindPoint::COMPUTE, compute);
            gpu.dev
                .cmd_dispatch(r.cmd, quarter.0.div_ceil(16), quarter.1.div_ceil(16), 1);
        }
        r.barrier(stored, L::GENERAL, L::SHADER_READ_ONLY_OPTIMAL);
    };
    let live_blur = |r: &Rec, blur: &dyn Fn(&Rec, &Image), blurred: &Image| {
        single(r, target, any, &|r| {
            r.draw(opaque, Some(wallpaper), full.bytes());
            split_cards(r, opaque);
            rounded_ends(r);
        });
        r.barrier(
            target,
            L::COLOR_ATTACHMENT_OPTIMAL,
            L::SHADER_READ_ONLY_OPTIMAL,
        );
        blur(r, target);
        r.barrier(
            target,
            L::SHADER_READ_ONLY_OPTIMAL,
            L::COLOR_ATTACHMENT_OPTIMAL,
        );
        r.begin(target, any, None);
        r.draw(opaque, Some(blurred), full.bytes());
        r.end();
    };
    let mut bar = Push::new([450.0, 3080.0, 540.0, 12.0]);
    bar.radius = 6.0;

    type Case<'a> = (&'a str, &'a Image, Option<&'a str>, Box<dyn Fn(&Rec) + 'a>);
    let mut cases: Vec<Case> = vec![
        (
            "cards/stock",
            target,
            None,
            Box::new(|r| cards(r, &|r, p| r.draw(stock, Some(small), &p.stock()))),
        ),
        (
            "cards/every branch",
            target,
            Some("cards/stock"),
            Box::new(|r| cards(r, &|r, p| r.draw(dynamic, Some(small), p.bytes()))),
        ),
        (
            "cards/plain",
            target,
            Some("cards/stock"),
            Box::new(|r| cards(r, &|r, p| r.draw(opaque, Some(small), p.bytes()))),
        ),
        (
            "cards/plain, blended",
            target,
            Some("cards/stock"),
            Box::new(|r| cards(r, &|r, p| r.draw(plain16, Some(small), p.bytes()))),
        ),
        (
            "full/stock",
            target,
            None,
            Box::new(|r| {
                single(r, target, any, &|r| {
                    r.draw(stock, Some(client), &full.stock())
                })
            }),
        ),
        (
            "full/every branch",
            target,
            Some("full/stock"),
            Box::new(|r| {
                single(r, target, any, &|r| {
                    r.draw(dynamic, Some(client), full.bytes())
                })
            }),
        ),
        (
            "full/specialised",
            target,
            Some("full/stock"),
            Box::new(|r| {
                single(r, target, any, &|r| {
                    r.draw(bare, Some(client), full.bytes())
                })
            }),
        ),
        (
            "full/highp",
            target,
            Some("full/stock"),
            Box::new(|r| {
                single(r, target, any, &|r| {
                    r.draw(plain32, Some(client), full.bytes())
                })
            }),
        ),
        (
            "full/mediump",
            target,
            Some("full/stock"),
            Box::new(|r| {
                single(r, target, any, &|r| {
                    r.draw(plain16, Some(client), full.bytes())
                })
            }),
        ),
        (
            "full/opaque",
            target,
            Some("full/stock"),
            Box::new(|r| {
                single(r, target, any, &|r| {
                    r.draw(opaque, Some(client), full.bytes())
                })
            }),
        ),
        (
            "target/clear first",
            target,
            Some("full/stock"),
            Box::new(|r| {
                single(r, target, clear, &|r| {
                    r.draw(opaque, Some(client), full.bytes())
                })
            }),
        ),
        (
            "target/load first",
            target,
            Some("full/stock"),
            Box::new(|r| {
                single(r, target, keep, &|r| {
                    r.draw(opaque, Some(client), full.bytes())
                })
            }),
        ),
        (
            "target/uncompressed",
            tiled,
            Some("full/stock"),
            Box::new(|r| {
                single(r, tiled, any, &|r| {
                    r.draw(opaque, Some(client), full.bytes())
                })
            }),
        ),
        (
            "target/linear",
            linear,
            Some("full/stock"),
            Box::new(|r| {
                single(r, linear, any, &|r| {
                    r.draw(opaque, Some(client), full.bytes())
                })
            }),
        ),
        (
            "target/linear, load",
            linear,
            Some("full/stock"),
            Box::new(|r| {
                single(r, linear, keep, &|r| {
                    r.draw(opaque, Some(client), full.bytes())
                })
            }),
        ),
        (
            "stack3/blended",
            target,
            None,
            Box::new(|r| {
                single(r, target, any, &|r| {
                    for t in [wallpaper, other, client] {
                        r.draw(plain16, Some(t), full.bytes())
                    }
                })
            }),
        ),
        (
            "stack3/opaque",
            target,
            Some("stack3/blended"),
            Box::new(|r| {
                single(r, target, any, &|r| {
                    for t in [wallpaper, other, client] {
                        r.draw(opaque, Some(t), full.bytes())
                    }
                })
            }),
        ),
        (
            "stack3/depth",
            target,
            Some("stack3/blended"),
            Box::new(|r| {
                to_draw(r, target);
                r.begin(target, any, Some(depth));
                for (p, t) in [(front, client), (middle, other), (back, wallpaper)] {
                    r.draw(p, Some(t), full.bytes());
                }
                r.end();
            }),
        ),
        (
            "overview/stock",
            target,
            None,
            Box::new(|r| {
                single(r, target, any, &|r| {
                    r.draw(stock, Some(wallpaper), &full.stock());
                    r.draw(stock, Some(client), &Push::new(CARD).rounded().stock());
                    r.draw(stock, Some(other), &Push::new(NEXT).rounded().stock());
                    r.draw(stock, Some(text), &Push::new(TEXT).stock());
                })
            }),
        ),
        (
            "overview/every branch",
            target,
            None,
            Box::new(|r| {
                single(r, target, any, &|r| {
                    r.draw(dynamic, Some(wallpaper), full.bytes());
                    r.draw(dynamic, Some(client), Push::new(CARD).rounded().bytes());
                    r.draw(dynamic, Some(other), Push::new(NEXT).rounded().bytes());
                    r.draw(dynamic, Some(text), Push::new(TEXT).bytes());
                })
            }),
        ),
        (
            "overview/specialised",
            target,
            Some("overview/every branch"),
            Box::new(|r| {
                single(r, target, any, &|r| {
                    r.draw(opaque, Some(wallpaper), full.bytes());
                    r.draw(round, Some(client), Push::new(CARD).rounded().bytes());
                    r.draw(round, Some(other), Push::new(NEXT).rounded().bytes());
                    r.draw(plain16, Some(text), Push::new(TEXT).bytes());
                })
            }),
        ),
        (
            "overview/+ split cards",
            target,
            Some("overview/every branch"),
            Box::new(|r| {
                single(r, target, any, &|r| {
                    r.draw(opaque, Some(wallpaper), full.bytes());
                    split_cards(r, opaque);
                    rounded_ends(r);
                })
            }),
        ),
        (
            "overview/+ nothing hidden",
            target,
            Some("overview/every branch"),
            Box::new(|r| {
                single(r, target, any, &|r| {
                    let (top, bottom) = (CARD[1] + RADIUS, CARD[1] + CARD[3] - RADIUS);
                    for part in [
                        [0.0, 0.0, W, top],
                        [0.0, bottom, W, H - bottom],
                        [180.0, top, 40.0, bottom - top],
                        [1220.0, top, 220.0, bottom - top],
                    ] {
                        r.draw(opaque, Some(wallpaper), full.part(part).bytes());
                    }
                    split_cards(r, opaque);
                    rounded_ends(r);
                })
            }),
        ),
        (
            "passes/one",
            linear,
            None,
            Box::new(|r| {
                single(r, linear, clear, &|r| {
                    r.draw(opaque, Some(wallpaper), full.bytes());
                    split_cards(r, opaque);
                    rounded_ends(r);
                })
            }),
        ),
        // A driver that submits after every texture ends up here.
        (
            "passes/one per draw",
            linear,
            Some("passes/one"),
            Box::new(|r| {
                single(r, linear, clear, &|r| {
                    r.draw(opaque, Some(wallpaper), full.bytes())
                });
                for (rect, tex) in [(CARD, client), (NEXT, other)] {
                    let card = Push::new(rect);
                    single(r, linear, keep, &|r| {
                        r.draw(opaque, Some(tex), card.part(middle_of(rect)).bytes())
                    });
                    single(r, linear, keep, &|r| {
                        for end in ends_of(rect) {
                            r.draw(round, Some(tex), card.rounded().part(end).bytes());
                        }
                    });
                }
                single(r, linear, keep, &|r| {
                    r.draw(plain16, Some(text), Push::new(TEXT).bytes())
                });
            }),
        ),
        (
            "handle/none",
            target,
            None,
            Box::new(|r| {
                single(r, target, any, &|r| {
                    r.draw(opaque, Some(client), full.bytes())
                })
            }),
        ),
        (
            "handle/copy",
            target,
            None,
            Box::new(|r| {
                single(r, target, any, &|r| {
                    r.draw(opaque, Some(client), full.bytes())
                });
                r.barrier(target, L::COLOR_ATTACHMENT_OPTIMAL, L::TRANSFER_SRC_OPTIMAL);
                r.barrier(strip, L::UNDEFINED, L::TRANSFER_DST_OPTIMAL);
                let one = vk::ImageSubresourceLayers::default()
                    .aspect_mask(vk::ImageAspectFlags::COLOR)
                    .layer_count(1);
                let copy = [vk::ImageCopy::default()
                    .src_subresource(one)
                    .dst_subresource(one)
                    .src_offset(vk::Offset3D {
                        x: 450,
                        y: 3086,
                        z: 0,
                    })
                    .extent(vk::Extent3D {
                        width: 540,
                        height: 1,
                        depth: 1,
                    })];
                unsafe {
                    gpu.dev.cmd_copy_image(
                        r.cmd,
                        target.image,
                        L::TRANSFER_SRC_OPTIMAL,
                        strip.image,
                        L::TRANSFER_DST_OPTIMAL,
                        &copy,
                    )
                };
                r.barrier(strip, L::TRANSFER_DST_OPTIMAL, L::SHADER_READ_ONLY_OPTIMAL);
                r.barrier(target, L::TRANSFER_SRC_OPTIMAL, L::COLOR_ATTACHMENT_OPTIMAL);
                r.begin(target, keep, None);
                r.draw(handle_tex, Some(strip), bar.bytes());
                r.end();
            }),
        ),
        (
            "handle/tile read",
            target,
            None,
            Box::new(|r| {
                single(r, target, any, &|r| {
                    r.draw(opaque, Some(client), full.bytes());
                    r.draw(handle_tile, None, bar.bytes());
                })
            }),
        ),
        (
            "blur/none",
            target,
            None,
            Box::new(|r| {
                single(r, target, any, &|r| {
                    r.draw(opaque, Some(wallpaper), full.bytes());
                    split_cards(r, opaque);
                    rounded_ends(r);
                })
            }),
        ),
        (
            "blur/fragment",
            target,
            None,
            Box::new(|r| live_blur(r, &fragment_blur, small_a)),
        ),
        (
            "blur/compute",
            target,
            Some("blur/fragment"),
            Box::new(|r| live_blur(r, &compute_blur, stored)),
        ),
        (
            "blur/compute, from the texture",
            target,
            None,
            Box::new(|r| {
                compute_blur(r, wallpaper);
                single(r, target, any, &|r| {
                    r.draw(opaque, Some(stored), full.bytes())
                });
            }),
        ),
    ];
    cases.retain(|c| filter.is_empty() || filter.iter().any(|f| c.0.starts_with(f.as_str())));
    ensure!(!cases.is_empty(), "nothing matches");

    // The loads read a target somebody has drawn before.
    gpu.once(|cmd| {
        let r = Rec {
            gpu,
            cmd,
            odd: false,
        };
        for image in [target, linear, tiled] {
            single(&r, image, clear, &|_| {});
        }
    })?;

    let queries = unsafe {
        gpu.dev.create_query_pool(
            &vk::QueryPoolCreateInfo::default()
                .query_type(vk::QueryType::TIMESTAMP)
                .query_count(2),
            None,
        )?
    };
    let fence = unsafe {
        gpu.dev
            .create_fence(&vk::FenceCreateInfo::default(), None)?
    };
    let info = vk::CommandBufferAllocateInfo::default()
        .command_pool(gpu.pool)
        .command_buffer_count(1);
    let cmd = unsafe { gpu.dev.allocate_command_buffers(&info)? };
    let frame = |case: &Case, odd: bool| -> Result<Sample> {
        let start = Instant::now();
        unsafe {
            let dev = &gpu.dev;
            dev.begin_command_buffer(
                cmd[0],
                &vk::CommandBufferBeginInfo::default()
                    .flags(vk::CommandBufferUsageFlags::ONE_TIME_SUBMIT),
            )?;
            dev.cmd_reset_query_pool(cmd[0], queries, 0, 2);
            dev.cmd_write_timestamp2(cmd[0], vk::PipelineStageFlags2::TOP_OF_PIPE, queries, 0);
            (case.3)(&Rec {
                gpu,
                cmd: cmd[0],
                odd,
            });
            dev.cmd_write_timestamp2(cmd[0], vk::PipelineStageFlags2::ALL_COMMANDS, queries, 1);
            dev.end_command_buffer(cmd[0])?;
            dev.queue_submit(
                gpu.queue,
                &[vk::SubmitInfo::default().command_buffers(&cmd)],
                fence,
            )?;
            let cpu = start.elapsed().as_secs_f64() * 1e3;
            dev.wait_for_fences(&[fence], true, 1_000_000_000)?;
            let wall = start.elapsed().as_secs_f64() * 1e3;
            dev.reset_fences(&[fence])?;
            let mut stamps = [0u64; 2];
            dev.get_query_pool_results(queries, 0, &mut stamps, vk::QueryResultFlags::TYPE_64)?;
            Ok(Sample {
                gpu: (stamps[1] - stamps[0]) as f64 * gpu.period / 1e6,
                cpu,
                wall,
            })
        }
    };

    let bytes = (TARGET.width * TARGET.height * 4) as usize;
    let (readback, pixels) = gpu.buffer(bytes)?;
    let shot = |case: &Case| -> Result<Vec<u8>> {
        frame(case, false)?;
        gpu.once(|cmd| {
            let r = Rec {
                gpu,
                cmd,
                odd: false,
            };
            r.barrier(case.1, L::COLOR_ATTACHMENT_OPTIMAL, L::TRANSFER_SRC_OPTIMAL);
            let copy = [vk::BufferImageCopy::default()
                .image_extent(TARGET.into())
                .image_subresource(
                    vk::ImageSubresourceLayers::default()
                        .aspect_mask(vk::ImageAspectFlags::COLOR)
                        .layer_count(1),
                )];
            unsafe {
                gpu.dev.cmd_copy_image_to_buffer(
                    cmd,
                    case.1.image,
                    L::TRANSFER_SRC_OPTIMAL,
                    readback,
                    &copy,
                )
            };
            r.barrier(case.1, L::TRANSFER_SRC_OPTIMAL, L::COLOR_ATTACHMENT_OPTIMAL);
        })?;
        Ok(unsafe { std::slice::from_raw_parts(pixels, bytes) }.to_vec())
    };
    for case in &cases {
        let image = shot(case)?;
        ensure!(image.iter().any(|b| *b != image[0]), "{} is blank", case.0);
        if let Ok(dir) = std::env::var("SHOTS") {
            let name = case.0.replace(['/', ' ', ',', '+'], "_");
            std::fs::write(format!("{dir}/{name}.rgba"), &image)?;
        }
        if let Some(reference) = case.2.and_then(|r| cases.iter().find(|c| c.0 == r)) {
            let wanted = shot(reference)?;
            let far = wanted
                .iter()
                .zip(&image)
                .map(|(a, b)| a.abs_diff(*b))
                .max()
                .unwrap();
            let count = wanted
                .iter()
                .zip(&image)
                .filter(|(a, b)| a.abs_diff(**b) > 2)
                .count();
            println!(
                "# pixels {:<32} against {:<22} max {far}, over 2: {count}",
                case.0, reference.0
            );
        }
    }

    let mut results = vec![Vec::new(); cases.len()];
    let mut walls = vec![Vec::new(); cases.len()];
    let mut cpus = vec![Vec::new(); cases.len()];
    for round in 0..rounds {
        for step in 0..cases.len() {
            // Alternate the direction, so heating does not favour one end.
            let index = if round % 2 == 0 {
                step
            } else {
                cases.len() - 1 - step
            };
            for i in 0..6 {
                frame(&cases[index], i % 2 == 0)?;
            }
            let mut samples = (0..40)
                .map(|i| frame(&cases[index], i % 2 == 0))
                .collect::<Result<Vec<_>>>()?;
            walls[index].extend(samples.iter().map(|s| s.wall));
            cpus[index].extend(samples.iter().map(|s| s.cpu));
            samples.sort_by(|a, b| a.gpu.total_cmp(&b.gpu));
            results[index].push(samples[20].gpu);
        }
    }
    println!(
        "{:<34}{:>9}{:>9}{:>9}  rounds",
        "case", "gpu ms", "cpu ms", "wall ms"
    );
    for (index, case) in cases.iter().enumerate() {
        let mut medians = results[index].clone();
        let shown: Vec<_> = medians.iter().map(|m| format!("{m:.2}")).collect();
        medians.sort_by(f64::total_cmp);
        walls[index].sort_by(f64::total_cmp);
        cpus[index].sort_by(f64::total_cmp);
        println!(
            "{:<34}{:>9.2}{:>9.2}{:>9.2}  {}",
            case.0,
            medians[medians.len() / 2],
            cpus[index][cpus[index].len() / 2],
            walls[index][walls[index].len() / 2],
            shown.join(" ")
        );
    }
    Ok(())
}
