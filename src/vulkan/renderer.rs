//! Smithay's renderer traits on Vulkan. A frame is a list of quads, drawn in one
//! render pass when it ends: on a tiled GPU a second pass costs as much as the
//! whole picture.
use super::{
    device::{Device, format},
    image::{COLOR, Texture},
    pipeline::{Program, Push},
    sync::{self, SyncFile},
};
use crate::scene::{Glass, Pane};
use anyhow::{Context, anyhow, ensure};
use ash::vk;
use smithay::{
    backend::{
        allocator::{
            Fourcc,
            dmabuf::{Dmabuf, WeakDmabuf},
            format::{FormatSet, get_bpp},
        },
        renderer::{
            Bind, Color32F, ContextId, DebugFlags, Frame, ImportDma, ImportDmaWl, ImportMem,
            ImportMemWl, Renderer, RendererSuper, Texture as _, TextureFilter, sync::SyncPoint,
        },
    },
    reexports::wayland_server::protocol::wl_buffer::WlBuffer,
    utils::{Buffer, Physical, Rectangle, Size, Transform},
    wayland::{
        compositor::SurfaceData,
        shm::{shm_format_to_fourcc, with_buffer_contents},
    },
};
use std::{
    collections::{HashMap, HashSet, VecDeque},
    fmt,
    marker::PhantomData,
    os::fd::{AsFd, OwnedFd},
    sync::{Arc, Mutex},
};

type Rect = Rectangle<i32, Physical>;

#[derive(Debug)]
pub struct Error(anyhow::Error);
impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{:#}", self.0)
    }
}
impl std::error::Error for Error {}
impl From<anyhow::Error> for Error {
    fn from(e: anyhow::Error) -> Self {
        Self(e)
    }
}
impl From<vk::Result> for Error {
    fn from(e: vk::Result) -> Self {
        Self(e.into())
    }
}
type Result<T> = std::result::Result<T, Error>;

/// The pictures of a surface in shared memory. A frame may still read the last
/// one while the client has a new one, so they take turns, and each remembers
/// what has changed since it was written.
#[derive(Default)]
struct Pictures(Vec<(Texture, Vec<Rectangle<i32, Buffer>>)>);

/// Damage in more pieces than this is copied as a whole.
const PIECES: usize = 32;

/// One submission: everything that may only be touched again once it is done.
struct Flight {
    cmd: vk::CommandBuffer,
    fence: vk::Fence,
    signal: vk::Semaphore,
    waits: Vec<vk::Semaphore>,
    queries: vk::QueryPool,
    tag: Option<u64>,
    textures: Vec<Texture>,
    busy: bool,
}

pub struct VulkanRenderer {
    pub dev: Arc<Device>,
    context: ContextId<Texture>,
    pool: vk::CommandPool,
    flights: Vec<Flight>,
    /// Client and interface buffers, and scanout buffers, by DMA-BUF.
    sampled: HashMap<WeakDmabuf, Texture>,
    targets: HashMap<WeakDmabuf, Texture>,
    /// Fences the next submission waits for.
    waits: Vec<OwnedFd>,
    /// One for each `Pane`.
    glass: [Blur; 3],
    debug: DebugFlags,
    /// Frames to time, and how long the GPU took for the last ones.
    pub measure: Option<u64>,
    pub measured: VecDeque<(u64, u64)>,
}

impl fmt::Debug for VulkanRenderer {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("VulkanRenderer")
            .field("device", &self.dev.name)
            .field("flights", &self.flights.len())
            .finish_non_exhaustive()
    }
}

/// How far the GPU may lag behind. The display holds one buffer and waits for
/// another, so a fourth frame would only add latency.
const FLIGHTS: usize = 4;

impl VulkanRenderer {
    pub fn new(dev: Arc<Device>) -> anyhow::Result<Self> {
        // SAFETY: plain creation; dropped after the device is idle.
        let pool = unsafe {
            dev.handle.create_command_pool(
                &vk::CommandPoolCreateInfo::default()
                    .flags(vk::CommandPoolCreateFlags::RESET_COMMAND_BUFFER)
                    .queue_family_index(dev.family),
                None,
            )?
        };
        Ok(Self {
            dev,
            context: ContextId::new(),
            pool,
            flights: Vec::new(),
            sampled: HashMap::new(),
            targets: HashMap::new(),
            waits: Vec::new(),
            glass: Default::default(),
            debug: DebugFlags::empty(),
            measure: None,
            measured: VecDeque::new(),
        })
    }

    /// Takes back what finished frames held.
    fn retire(&mut self) -> anyhow::Result<()> {
        for flight in &mut self.flights {
            // SAFETY: the fence belongs to a submitted flight.
            if !flight.busy || !unsafe { self.dev.handle.get_fence_status(flight.fence)? } {
                continue;
            }
            flight.busy = false;
            flight.textures.clear();
            if let Some(tag) = flight.tag.take() {
                let mut stamps = [0u64; 2];
                // SAFETY: both queries were written by this flight.
                let read = unsafe {
                    self.dev.handle.get_query_pool_results(
                        flight.queries,
                        0,
                        &mut stamps,
                        vk::QueryResultFlags::TYPE_64,
                    )
                };
                if read.is_ok() {
                    let ns = stamps[1].saturating_sub(stamps[0]) as f64 * self.dev.period;
                    self.measured.push_back((tag, ns as u64));
                    if self.measured.len() > 64 {
                        self.measured.pop_front();
                    }
                }
            }
        }
        self.sampled.retain(|key, _| !key.is_gone());
        self.targets.retain(|key, _| !key.is_gone());
        Ok(())
    }

    fn flight(&mut self) -> anyhow::Result<usize> {
        self.retire()?;
        if let Some(index) = self.flights.iter().position(|f| !f.busy) {
            return Ok(index);
        }
        if self.flights.len() >= FLIGHTS {
            let fences: Vec<_> = self.flights.iter().map(|f| f.fence).collect();
            // SAFETY: fences of submitted flights. A second means a hung GPU.
            unsafe {
                self.dev
                    .handle
                    .wait_for_fences(&fences, false, 1_000_000_000)?;
            }
            self.retire()?;
            return self
                .flights
                .iter()
                .position(|f| !f.busy)
                .context("no frame finished");
        }
        // SAFETY: plain creation; dropped after the device is idle.
        unsafe {
            let dev = &self.dev.handle;
            let info = vk::CommandBufferAllocateInfo::default()
                .command_pool(self.pool)
                .command_buffer_count(1);
            self.flights.push(Flight {
                cmd: dev.allocate_command_buffers(&info)?[0],
                fence: dev.create_fence(&vk::FenceCreateInfo::default(), None)?,
                signal: self.dev.signal_semaphore()?,
                waits: Vec::new(),
                queries: dev.create_query_pool(
                    &vk::QueryPoolCreateInfo::default()
                        .query_type(vk::QueryType::TIMESTAMP)
                        .query_count(2),
                    None,
                )?,
                tag: None,
                textures: Vec::new(),
                busy: false,
            });
        }
        Ok(self.flights.len() - 1)
    }

    /// Whether a submission still reads the texture.
    fn in_flight(&self, texture: &Texture) -> bool {
        self.flights
            .iter()
            .filter(|f| f.busy)
            .flat_map(|f| &f.textures)
            .any(|t| Arc::ptr_eq(&t.0, &texture.0))
    }

    /// Whether the picture behind `glass` has to be blurred, to show `shown`.
    pub fn stale(&self, glass: &Glass, shown: Shown) -> bool {
        match self.glass[glass.pane as usize].shown {
            Some(old) if glass.live => old != shown,
            Some((transform, ..)) => transform != shown.0,
            None => true,
        }
    }

    /// Runs the passes one after the other. Returns the end of the submission.
    fn submit(&mut self, passes: Vec<Pass>) -> anyhow::Result<SyncPoint> {
        let index = self.flight()?;
        let dev = self.dev.clone();

        // What clients and GLES still write has to be finished first.
        let mut seen = HashSet::new();
        let mut textures: Vec<Texture> = Vec::new();
        for texture in passes
            .iter()
            .flat_map(|p| &p.ops)
            .filter_map(|op| op.texture.as_ref())
        {
            if seen.insert(Arc::as_ptr(&texture.0)) {
                textures.push(texture.clone());
            }
        }
        let mut waits = std::mem::take(&mut self.waits);
        let mut read = Vec::new();
        for texture in &textures {
            if let Some(dmabuf) = texture.0.dmabuf.as_ref().and_then(|d| d.upgrade()) {
                for plane in dmabuf.handles() {
                    waits.extend(sync::writers(plane).unwrap_or_default());
                }
                read.push(dmabuf);
            }
        }

        let flight = &mut self.flights[index];
        while flight.waits.len() < waits.len() {
            // SAFETY: plain creation; lives with the flight.
            let semaphore = unsafe {
                dev.handle
                    .create_semaphore(&vk::SemaphoreCreateInfo::default(), None)?
            };
            flight.waits.push(semaphore);
        }
        let wait_count = waits.len();
        for (semaphore, fence) in flight.waits.iter().zip(waits) {
            dev.import_semaphore(*semaphore, fence)?;
        }

        let cmd = flight.cmd;
        let vk_dev = &dev.handle;
        // SAFETY: the flight is idle, so its command buffer and fence are ours.
        // The flight keeps every object that the commands name until the fence
        // signals. Layouts follow the order of recording, which is the order
        // of submission on the one queue.
        let fence = unsafe {
            vk_dev.reset_fences(&[flight.fence])?;
            vk_dev.begin_command_buffer(
                cmd,
                &vk::CommandBufferBeginInfo::default()
                    .flags(vk::CommandBufferUsageFlags::ONE_TIME_SUBMIT),
            )?;
            flight.tag = self.measure.take();
            if flight.tag.is_some() {
                vk_dev.cmd_reset_query_pool(cmd, flight.queries, 0, 2);
                vk_dev.cmd_write_timestamp2(
                    cmd,
                    vk::PipelineStageFlags2::TOP_OF_PIPE,
                    flight.queries,
                    0,
                );
            }
            let (mut before, mut after) = (Vec::new(), Vec::new());
            for texture in textures.iter().filter(|t| t.0.dmabuf.is_some()) {
                let (shared, sample) = (vk::ImageLayout::GENERAL, texture.sampled());
                let color = texture.0.video.as_ref().map(|v| v.image);
                for image in std::iter::once(texture.0.image).chain(color) {
                    before.push(acquire(&dev, texture.barrier(shared, sample).image(image)));
                    after.push(release(&dev, texture.barrier(sample, shared).image(image)));
                }
            }
            for pass in &passes {
                pass.record(&dev, cmd, std::mem::take(&mut before), &mut after)?;
            }
            barriers(vk_dev, cmd, &after);
            if flight.tag.is_some() {
                vk_dev.cmd_write_timestamp2(
                    cmd,
                    vk::PipelineStageFlags2::ALL_COMMANDS,
                    flight.queries,
                    1,
                );
            }
            vk_dev.end_command_buffer(cmd)?;
            let stages = vec![
                vk::PipelineStageFlags::FRAGMENT_SHADER
                    | vk::PipelineStageFlags::COLOR_ATTACHMENT_OUTPUT;
                wait_count
            ];
            vk_dev.queue_submit(
                dev.queue,
                &[vk::SubmitInfo::default()
                    .wait_semaphores(&flight.waits[..wait_count])
                    .wait_dst_stage_mask(&stages)
                    .command_buffers(&[cmd])
                    .signal_semaphores(&[flight.signal])],
                flight.fence,
            )?;
            flight.busy = true;
            dev.export_semaphore(flight.signal)?
        };
        textures.extend(passes.into_iter().map(|p| p.target));
        flight.textures = textures;
        for dmabuf in read {
            for plane in dmabuf.handles() {
                // A client that ignores releases still must not overwrite it.
                let _ = sync::reads(plane, fence.as_fd());
            }
        }
        Ok(SyncPoint::from(SyncFile(fence)))
    }
}

/// How much of the glass is its own colour and how much is the picture behind it.
const TINT: f32 = 0.75;
const PICTURE: f32 = 0.6;
const COLOURFUL: f32 = 1.6;

/// The turn of the screen, the contents of its windows and the plan of its quads.
type Shown = (Transform, u64, u64);

/// What lies behind a pane of glass.
#[derive(Default)]
struct Blur {
    /// Pictures at 1/8, 1/16, … of the screen's size. The first is the result.
    levels: Vec<Texture>,
    shown: Option<Shown>,
}

impl Blur {
    fn fit(
        &mut self,
        dev: &Arc<Device>,
        size: Size<i32, Buffer>,
        code: Fourcc,
    ) -> anyhow::Result<()> {
        let first = Size::from(((size.w / 8).max(1), (size.h / 8).max(1)));
        let fits = |t: &Texture| t.0.size == first && t.0.code == code;
        if !self.levels.first().is_some_and(fits) {
            self.levels = (0..LEVELS)
                .map(|i| {
                    let size = Size::from(((first.w >> i).max(1), (first.h >> i).max(1)));
                    Texture::target(dev, code, size)
                })
                .collect::<anyhow::Result<_>>()?;
        }
        Ok(())
    }
}

/// How often a blur halves the picture, counting from an eighth of the screen.
/// So small, a quad samples a few of the pixels it stands for. The blur hides
/// that.
const LEVELS: usize = 3;

/// One render pass.
struct Pass {
    target: Texture,
    ops: Vec<Op>,
    /// Size of the space that the quads are placed in. It fills the target.
    space: (f32, f32),
}

type Barrier = vk::ImageMemoryBarrier2<'static>;

/// The image comes from another API or device.
fn acquire(dev: &Device, barrier: Barrier) -> Barrier {
    barrier
        .src_queue_family_index(vk::QUEUE_FAMILY_FOREIGN_EXT)
        .dst_queue_family_index(dev.family)
}

fn release(dev: &Device, barrier: Barrier) -> Barrier {
    barrier
        .src_queue_family_index(dev.family)
        .dst_queue_family_index(vk::QUEUE_FAMILY_FOREIGN_EXT)
}

impl Pass {
    /// SAFETY: `cmd` is recording outside a render pass, and what this pass
    /// names lives until it has run.
    unsafe fn record(
        &self,
        dev: &Device,
        cmd: vk::CommandBuffer,
        mut before: Vec<Barrier>,
        after: &mut Vec<Barrier>,
    ) -> anyhow::Result<()> {
        let vk_dev = &dev.handle;
        let target = &self.target;
        let (w, h) = self.space;

        // Only the tiles under the drawing are read and written.
        let area = self.ops.iter().fold(None, |all: Option<[f32; 4]>, op| {
            let [x, y, rw, rh] = op.push.rect;
            let new = [x, y, x + rw, y + rh];
            Some(all.map_or(new, |all| {
                [
                    all[0].min(new[0]),
                    all[1].min(new[1]),
                    all[2].max(new[2]),
                    all[3].max(new[3]),
                ]
            }))
        });
        let area = area.map(|[x0, y0, x1, y1]| {
            [
                x0.clamp(0., w),
                y0.clamp(0., h),
                x1.clamp(0., w),
                y1.clamp(0., h),
            ]
        });

        let mut ops = self.ops.as_slice();
        let mut load = vk::AttachmentLoadOp::LOAD;
        let mut clear = [0.; 4];
        if let (Some(first), Some(area)) = (ops.first(), area) {
            let [x, y, rw, rh] = first.push.rect;
            let covers = x <= area[0] && y <= area[1] && x + rw >= area[2] && y + rh >= area[3];
            if covers && !first.blend {
                match first.program {
                    Program::Solid => {
                        load = vk::AttachmentLoadOp::CLEAR;
                        clear = first.push.color;
                        ops = &ops[1..];
                    }
                    Program::Texture
                    | Program::Video
                    | Program::Shrink
                    | Program::Grow
                    | Program::Glass => {
                        load = vk::AttachmentLoadOp::DONT_CARE;
                    }
                    _ => {}
                }
            }
        }

        let mut seen = HashSet::new();
        for texture in ops.iter().filter_map(|op| op.texture.as_ref()) {
            if texture.0.dmabuf.is_none() && seen.insert(Arc::as_ptr(&texture.0)) {
                let read = texture.sampled();
                let old = texture.move_to(read);
                if old != read {
                    before.push(texture.barrier(old, read));
                }
            }
        }
        let paint = vk::ImageLayout::COLOR_ATTACHMENT_OPTIMAL;
        let whole = area == Some([0., 0., w, h]) && load != vk::AttachmentLoadOp::LOAD;
        let old = target.move_to(if target.0.dmabuf.is_some() {
            vk::ImageLayout::GENERAL
        } else {
            paint
        });
        let from = if whole {
            vk::ImageLayout::UNDEFINED
        } else {
            old
        };
        let mut enter = target.barrier(from, paint);
        if target.0.dmabuf.is_some() {
            if !whole {
                enter = acquire(dev, enter);
            }
            after.push(release(
                dev,
                target.barrier(paint, vk::ImageLayout::GENERAL),
            ));
        } else if whole {
            // The last pass may still read what this one replaces.
            enter.src_stage_mask = vk::PipelineStageFlags2::FRAGMENT_SHADER
                | vk::PipelineStageFlags2::COLOR_ATTACHMENT_OUTPUT;
        }
        before.push(enter);
        barriers(vk_dev, cmd, &before);

        let Some([x0, y0, x1, y1]) = area.filter(|[x0, y0, x1, y1]| x1 > x0 && y1 > y0) else {
            return Ok(());
        };
        let size = target.size();
        let (tw, th) = (size.w as f32, size.h as f32);
        let (sx, sy) = (tw / w, th / h);
        let color = [vk::RenderingAttachmentInfo::default()
            .image_view(target.0.target.context("not a render target")?)
            .image_layout(paint)
            .load_op(load)
            .store_op(vk::AttachmentStoreOp::STORE)
            .clear_value(vk::ClearValue {
                color: vk::ClearColorValue { float32: clear },
            })];
        let (x0, y0) = ((x0 * sx).floor(), (y0 * sy).floor());
        let (x1, y1) = ((x1 * sx).ceil().min(tw), (y1 * sy).ceil().min(th));
        let scissor = vk::Rect2D {
            offset: vk::Offset2D {
                x: x0 as i32,
                y: y0 as i32,
            },
            extent: vk::Extent2D {
                width: (x1 - x0) as u32,
                height: (y1 - y0) as u32,
            },
        };
        let viewport = vk::Viewport {
            width: tw,
            height: th,
            max_depth: 1.,
            ..Default::default()
        };
        // SAFETY: as for this function.
        unsafe {
            vk_dev.cmd_begin_rendering(
                cmd,
                &vk::RenderingInfo::default()
                    .render_area(scissor)
                    .layer_count(1)
                    .color_attachments(&color),
            );
            vk_dev.cmd_set_viewport(cmd, 0, &[viewport]);
            vk_dev.cmd_set_scissor(cmd, 0, &[scissor]);
            let (mut pipeline, mut view) = (vk::Pipeline::null(), vk::ImageView::null());
            for op in ops {
                let wanted = dev
                    .pipelines
                    .get(vk_dev, op.program, op.blend, target.0.format)?;
                if wanted != pipeline {
                    pipeline = wanted;
                    vk_dev.cmd_bind_pipeline(cmd, vk::PipelineBindPoint::GRAPHICS, pipeline);
                }
                if let Some(texture) = &op.texture
                    && texture.0.view != view
                {
                    view = texture.0.view;
                    let color = texture.0.video.as_ref().map(|v| v.view);
                    let images = [Some(view), color].map(|view| {
                        [vk::DescriptorImageInfo {
                            sampler: dev.pipelines.linear,
                            image_view: view.unwrap_or_default(),
                            image_layout: texture.sampled(),
                        }]
                    });
                    let write = |binding: usize| {
                        vk::WriteDescriptorSet::default()
                            .dst_binding(binding as u32)
                            .descriptor_type(vk::DescriptorType::COMBINED_IMAGE_SAMPLER)
                            .image_info(&images[binding])
                    };
                    let writes = [write(0), write(1)];
                    dev.push.cmd_push_descriptor_set(
                        cmd,
                        vk::PipelineBindPoint::GRAPHICS,
                        dev.pipelines.layout,
                        0,
                        &writes[..1 + usize::from(color.is_some())],
                    );
                }
                let push = Push {
                    target: [w, h],
                    ..op.push
                };
                dev.pipelines.push(vk_dev, cmd, &push);
                vk_dev.cmd_draw(cmd, 4, 1, 0, 0);
            }
            vk_dev.cmd_end_rendering(cmd);
        }
        Ok(())
    }
}

impl Drop for VulkanRenderer {
    fn drop(&mut self) {
        // SAFETY: nothing runs once the device is idle.
        unsafe {
            let dev = &self.dev.handle;
            let _ = dev.device_wait_idle();
            for flight in self.flights.drain(..) {
                dev.destroy_fence(flight.fence, None);
                dev.destroy_semaphore(flight.signal, None);
                for semaphore in flight.waits {
                    dev.destroy_semaphore(semaphore, None);
                }
                dev.destroy_query_pool(flight.queries, None);
            }
            dev.destroy_command_pool(self.pool, None);
        }
    }
}

fn barriers(dev: &ash::Device, cmd: vk::CommandBuffer, list: &[vk::ImageMemoryBarrier2<'_>]) {
    if !list.is_empty() {
        let info = vk::DependencyInfo::default().image_memory_barriers(list);
        // SAFETY: `cmd` is recording outside a render pass.
        unsafe { dev.cmd_pipeline_barrier2(cmd, &info) };
    }
}

impl Texture {
    fn move_to(&self, layout: vk::ImageLayout) -> vk::ImageLayout {
        std::mem::replace(&mut self.0.layout.lock().unwrap(), layout)
    }

    fn barrier(
        &self,
        from: vk::ImageLayout,
        to: vk::ImageLayout,
    ) -> vk::ImageMemoryBarrier2<'static> {
        use vk::{AccessFlags2 as A, ImageLayout as L, PipelineStageFlags2 as S};
        let side = |layout| match layout {
            L::COLOR_ATTACHMENT_OPTIMAL => (
                S::COLOR_ATTACHMENT_OUTPUT,
                A::COLOR_ATTACHMENT_WRITE | A::COLOR_ATTACHMENT_READ,
            ),
            L::SHADER_READ_ONLY_OPTIMAL => (S::FRAGMENT_SHADER, A::SHADER_SAMPLED_READ),
            // The other side is a semaphore. Name only the stages that wait for
            // it: the driver runs vertex and compute work on queues of their
            // own, and a wider barrier would stop those too.
            L::GENERAL => (S::FRAGMENT_SHADER | S::COLOR_ATTACHMENT_OUTPUT, A::NONE),
            L::PREINITIALIZED => (S::HOST, A::HOST_WRITE),
            _ => (S::NONE, A::NONE),
        };
        let ((src, src_access), (mut dst, mut dst_access)) = (side(from), side(to));
        if from == L::PREINITIALIZED {
            (dst, dst_access) = (S::FRAGMENT_SHADER, A::SHADER_SAMPLED_READ);
        }
        vk::ImageMemoryBarrier2::default()
            .src_stage_mask(src)
            .src_access_mask(src_access)
            .dst_stage_mask(dst)
            .dst_access_mask(dst_access)
            .old_layout(from)
            .new_layout(to)
            .src_queue_family_index(vk::QUEUE_FAMILY_IGNORED)
            .dst_queue_family_index(vk::QUEUE_FAMILY_IGNORED)
            .image(self.0.image)
            .subresource_range(COLOR)
    }
}

/// One quad of a frame.
#[derive(Clone)]
struct Op {
    program: Program,
    blend: bool,
    texture: Option<Texture>,
    push: Push,
}

/// A bound target.
#[derive(Debug)]
pub struct Target<'a>(pub(super) Texture, PhantomData<&'a mut ()>);

impl smithay::backend::renderer::Texture for Target<'_> {
    fn width(&self) -> u32 {
        self.0.width()
    }
    fn height(&self) -> u32 {
        self.0.height()
    }
    fn format(&self) -> Option<Fourcc> {
        self.0.format()
    }
}

/// The linear part of a transform, with y pointing up.
fn turn(transform: Transform, x: f64, y: f64) -> (f64, f64) {
    match transform {
        Transform::Normal => (x, y),
        Transform::_90 => (y, -x),
        Transform::_180 => (-x, -y),
        Transform::_270 => (-y, x),
        Transform::Flipped => (-x, y),
        Transform::Flipped90 => (y, x),
        Transform::Flipped180 => (x, -y),
        Transform::Flipped270 => (-y, -x),
    }
}

/// From logical output pixels to framebuffer pixels and back.
#[derive(Clone, Copy)]
struct Placement {
    x: (f64, f64),
    y: (f64, f64),
    origin: (f64, f64),
}

impl Placement {
    fn new(logical: Size<i32, Physical>, transform: Transform) -> Self {
        let (w, h) = (f64::from(logical.w), f64::from(logical.h));
        let buffer = transform.transform_size(logical);
        let (bw, bh) = (f64::from(buffer.w), f64::from(buffer.h));
        let at = |x: f64, y: f64| {
            let (qx, qy) = turn(transform, 2. * x / w - 1., 1. - 2. * y / h);
            ((qx + 1.) / 2. * bw, (1. - qy) / 2. * bh)
        };
        let origin = at(0., 0.);
        let step = |p: (f64, f64)| ((p.0 - origin.0).round(), (p.1 - origin.1).round());
        Self {
            x: step(at(1., 0.)),
            y: step(at(0., 1.)),
            origin: (origin.0.round(), origin.1.round()),
        }
    }

    fn point(&self, x: f64, y: f64) -> (f64, f64) {
        (
            self.origin.0 + x * self.x.0 + y * self.y.0,
            self.origin.1 + x * self.x.1 + y * self.y.1,
        )
    }

    /// The axes are a signed permutation, so the inverse is the transpose.
    fn back(&self, x: f64, y: f64) -> (f64, f64) {
        let (x, y) = (x - self.origin.0, y - self.origin.1);
        (x * self.x.0 + y * self.x.1, x * self.y.0 + y * self.y.1)
    }

    fn rect(&self, r: Rect) -> [f64; 4] {
        let a = self.point(r.loc.x.into(), r.loc.y.into());
        let b = self.point(
            f64::from(r.loc.x) + f64::from(r.size.w),
            f64::from(r.loc.y) + f64::from(r.size.h),
        );
        [
            a.0.min(b.0),
            a.1.min(b.1),
            (a.0 - b.0).abs(),
            (a.1 - b.1).abs(),
        ]
    }
}

/// Texture coordinates of a point in `dst`, as Smithay's `build_texture_mat`.
#[derive(Clone, Copy)]
struct Mapping {
    src: Rectangle<f64, Buffer>,
    dst: Rect,
    texture: (f64, f64),
    transform: Transform,
    y_inverted: bool,
}

impl Mapping {
    fn unit(dst: Rect) -> Self {
        Self {
            src: Rectangle::from_size((1., 1.).into()),
            dst,
            texture: (1., 1.),
            transform: Transform::Normal,
            y_inverted: false,
        }
    }

    fn at(&self, x: f64, y: f64) -> (f64, f64) {
        let size = self.transform.transform_size(self.src.size);
        let (w, h) = (size.w, size.h);
        let x = (x - f64::from(self.dst.loc.x)) * w / f64::from(self.dst.size.w);
        let y = (y - f64::from(self.dst.loc.y)) * h / f64::from(self.dst.size.h);
        let (x, y) = turn(self.transform, x, y);
        let (dx, dy) = match self.transform {
            Transform::Normal | Transform::Flipped90 => (0., 0.),
            Transform::_90 => (0., w),
            Transform::_180 => (w, h),
            Transform::_270 => (h, 0.),
            Transform::Flipped => (w, 0.),
            Transform::Flipped180 => (0., h),
            Transform::Flipped270 => (h, w),
        };
        let u = (self.src.loc.x + x + dx) / self.texture.0;
        let v = (self.src.loc.y + y + dy) / self.texture.1;
        (u, if self.y_inverted { 1. - v } else { v })
    }
}

pub struct VulkanFrame<'frame, 'buffer> {
    renderer: &'frame mut VulkanRenderer,
    target: &'frame Target<'buffer>,
    transform: Transform,
    placement: Placement,
    ops: Vec<Op>,
    /// Panes to blur: how many quads are behind each, and its colour.
    frosts: Vec<(usize, Pane, [f32; 4])>,
}

impl VulkanFrame<'_, '_> {
    /// Framebuffer pixels of an output rectangle: x, y, width, height.
    pub fn place(&self, r: Rect) -> [f32; 4] {
        self.placement.rect(r).map(|v| v as f32)
    }

    fn quad(
        &mut self,
        program: Program,
        blend: bool,
        area: Rect,
        source: Option<(Option<&Texture>, Mapping)>,
        push: Push,
    ) {
        if area.is_empty() {
            return;
        }
        let rect @ [x, y, w, h] = self.placement.rect(area);
        let mut push = Push {
            rect: rect.map(|v| v as f32),
            ..push
        };
        if let Some((_, map)) = source {
            let uv = |x, y| {
                let (x, y) = self.placement.back(x, y);
                map.at(x, y)
            };
            let (o, a, b) = (uv(x, y), uv(x + w, y), uv(x, y + h));
            push.uv = [o.0, o.1, a.0 - o.0, a.1 - o.1].map(|v| v as f32);
            push.uv_y = [b.0 - o.0, b.1 - o.1].map(|v| v as f32);
        }
        self.ops.push(Op {
            program,
            blend,
            texture: source.and_then(|(t, _)| t.cloned()),
            push,
        });
    }

    /// A program over `dst` with texture coordinates from 0 to 1 across it.
    /// `damage` is relative to `dst`, as in Smithay.
    pub fn draw(
        &mut self,
        program: Program,
        texture: &Texture,
        dst: Rect,
        damage: &[Rect],
        push: Push,
    ) {
        let map = Mapping::unit(dst);
        for area in damage {
            let area = Rectangle::new(dst.loc + area.loc, area.size);
            self.quad(program, true, area, Some((Some(texture), map)), push);
        }
    }

    /// A program without a texture, with coordinates from 0 to 1 across `dst`.
    pub fn over(&mut self, program: Program, dst: Rect, damage: &[Rect], push: Push) {
        let map = Mapping::unit(dst);
        for area in damage {
            let area = Rectangle::new(dst.loc + area.loc, area.size);
            self.quad(program, true, area, Some((None, map)), push);
        }
    }

    /// Replaces `dst` with what a program makes of a texture.
    pub fn fill(
        &mut self,
        program: Program,
        texture: &Texture,
        src: Rectangle<f64, Buffer>,
        dst: Rect,
        transform: Transform,
        push: Push,
    ) {
        let map = Mapping {
            src,
            dst,
            texture: texture.dimensions(),
            transform,
            y_inverted: texture.0.y_inverted,
        };
        self.quad(program, false, dst, Some((Some(texture), map)), push);
    }

    /// The number of quads so far.
    pub fn len(&self) -> usize {
        self.ops.len()
    }

    /// Draws `glass` where the screen is damaged. With `shown`, it first blurs
    /// what the first `below` quads draw.
    pub fn frost(
        &mut self,
        glass: &Glass,
        damage: &[Rect],
        below: usize,
        shown: Option<Shown>,
    ) -> Result<()> {
        let size = self.target.0.size();
        let blur = &mut self.renderer.glass[glass.pane as usize];
        blur.fit(&self.renderer.dev, size, self.target.0.0.code)?;
        if shown.is_some() {
            blur.shown = shown;
            self.frosts.push((below, glass.pane, glass.tint));
        }
        let texture = blur.levels[0].clone();
        let mut whole = glass.bounds;
        if glass.foot {
            // The rounding below would begin where the glass has ended.
            whole.size.h += glass.radius;
        }
        let [x, y, w, h] = self.place(whole);
        let edge = Push {
            a: [x + w / 2., y + h / 2., w / 2., h / 2.],
            b: [glass.radius as f32, 0., 0., 0.],
            ..Default::default()
        };
        let (middle, bands) = glass.bands();
        let mut draw = |program, blend, part: Rect, push: Push| {
            for area in damage.iter().filter_map(|d| d.intersection(part)) {
                let [x, y, w, h] = self.place(area);
                if w <= 0. || h <= 0. {
                    continue;
                }
                let (sw, sh) = (size.w as f32, size.h as f32);
                self.ops.push(Op {
                    program,
                    blend,
                    texture: Some(texture.clone()),
                    push: Push {
                        rect: [x, y, w, h],
                        uv: [x / sw, y / sh, w / sw, 0.],
                        uv_y: [0., h / sh],
                        ..push
                    },
                });
            }
        };
        draw(Program::Frost, false, middle, Push::default());
        for band in bands {
            draw(Program::FrostEdge, true, band, edge);
        }
        Ok(())
    }

    /// The passes that blur what the first `below` quads draw. The scene is
    /// drawn a second time, small: to take it from the screen's own pass would
    /// send all its tiles to memory and back.
    fn blur(&self, below: usize, pane: Pane, tint: [f32; 4]) -> Vec<Pass> {
        let levels = &self.renderer.glass[pane as usize].levels;
        let size = self.target.0.size();
        let space = (size.w as f32, size.h as f32);
        // The handle reads the tile and lies above the glass anyway.
        let scene = self.ops[..below]
            .iter()
            .filter(|op| op.program != Program::Handle)
            .cloned()
            .collect();
        let mut passes = vec![Pass {
            target: levels[0].clone(),
            ops: scene,
            space,
        }];
        let mut step = |program, from: usize, to: usize| {
            let source = &levels[from];
            let (w, h) = source.dimensions();
            passes.push(Pass {
                target: levels[to].clone(),
                ops: vec![Op {
                    program,
                    blend: false,
                    texture: Some(source.clone()),
                    push: Push {
                        rect: [0., 0., space.0, space.1],
                        uv: [0., 0., 1., 0.],
                        uv_y: [0., 1.],
                        a: [0.5 / w as f32, 0.5 / h as f32, PICTURE, COLOURFUL],
                        color: [tint[0], tint[1], tint[2], TINT],
                        ..Default::default()
                    },
                }],
                space,
            });
        };
        for level in 1..LEVELS {
            step(Program::Shrink, level - 1, level);
        }
        for level in (2..LEVELS).rev() {
            step(Program::Grow, level, level - 1);
        }
        step(Program::Glass, 1, 0);
        passes
    }

    /// The pill at the bottom, shaded by what is under it.
    pub fn handle(&mut self, bounds: Rect) {
        let [x, y, w, h] = self.place(bounds);
        let push = Push {
            a: [x + w / 2., y + h / 2., w / 2., h / 2.],
            ..Default::default()
        };
        self.quad(Program::Handle, false, bounds, None, push);
    }
}

impl Frame for VulkanFrame<'_, '_> {
    type Error = Error;
    type TextureId = Texture;

    fn context_id(&self) -> ContextId<Texture> {
        self.renderer.context.clone()
    }

    fn clear(&mut self, color: Color32F, at: &[Rect]) -> Result<()> {
        let push = Push {
            color: color.components(),
            ..Default::default()
        };
        for area in at {
            self.quad(Program::Solid, false, *area, None, push);
        }
        Ok(())
    }

    fn draw_solid(&mut self, dst: Rect, damage: &[Rect], color: Color32F) -> Result<()> {
        let push = Push {
            color: color.components(),
            ..Default::default()
        };
        for area in damage {
            let area = Rectangle::new(dst.loc + area.loc, area.size);
            if let Some(area) = area.intersection(dst) {
                self.quad(Program::Solid, !color.is_opaque(), area, None, push);
            }
        }
        Ok(())
    }

    fn render_texture_from_to(
        &mut self,
        texture: &Texture,
        src: Rectangle<f64, Buffer>,
        dst: Rect,
        damage: &[Rect],
        opaque_regions: &[Rect],
        src_transform: Transform,
        alpha: f32,
    ) -> Result<()> {
        if dst.is_empty() || src.is_empty() {
            return Ok(());
        }
        let map = Mapping {
            src,
            dst,
            texture: texture.dimensions(),
            transform: src_transform,
            y_inverted: texture.0.y_inverted,
        };
        let (program, a, b) = match &texture.0.video {
            Some(video) => (Program::Video, video.a, video.b),
            None => (Program::Texture, [0.; 4], [0.; 4]),
        };
        let push = Push {
            color: [alpha; 4],
            a,
            b,
            ..Default::default()
        };
        // Opaque parts go without blending, so that the GPU can drop what is
        // under them.
        let local = Rectangle::from_size(dst.size);
        let whole = [local];
        let solid: &[Rect] = match (alpha >= 1., texture.opaque()) {
            (true, true) => &whole,
            (true, false) => opaque_regions,
            (false, _) => &[],
        };
        for area in damage.iter().filter_map(|a| a.intersection(local)) {
            let place = |r: Rect| Rectangle::new(dst.loc + r.loc, r.size);
            let mut rest = vec![area];
            for part in solid.iter().filter_map(|r| r.intersection(area)) {
                // Overlapping regions must not draw a pixel twice.
                for piece in rest.iter().filter_map(|r| r.intersection(part)) {
                    self.quad(
                        program,
                        false,
                        place(piece),
                        Some((Some(texture), map)),
                        push,
                    );
                }
                rest = Rectangle::subtract_rects_many_in_place(rest, [part]);
            }
            for piece in rest {
                self.quad(
                    program,
                    true,
                    place(piece),
                    Some((Some(texture), map)),
                    push,
                );
            }
        }
        Ok(())
    }

    fn transformation(&self) -> Transform {
        self.transform
    }

    fn wait(&mut self, sync: &SyncPoint) -> Result<()> {
        self.renderer.wait(sync)
    }

    fn finish(self) -> Result<SyncPoint> {
        let mut passes: Vec<_> = self
            .frosts
            .iter()
            .flat_map(|(below, pane, tint)| self.blur(*below, *pane, *tint))
            .collect();
        let size = self.target.0.size();
        passes.push(Pass {
            target: self.target.0.clone(),
            ops: self.ops,
            space: (size.w as f32, size.h as f32),
        });
        Ok(self.renderer.submit(passes)?)
    }
}

impl RendererSuper for VulkanRenderer {
    type Error = Error;
    type TextureId = Texture;
    type Framebuffer<'buffer> = Target<'buffer>;
    type Frame<'frame, 'buffer>
        = VulkanFrame<'frame, 'buffer>
    where
        'buffer: 'frame,
        Self: 'frame;
}

impl Renderer for VulkanRenderer {
    fn context_id(&self) -> ContextId<Texture> {
        self.context.clone()
    }
    fn downscale_filter(&mut self, _: TextureFilter) -> Result<()> {
        Ok(())
    }
    fn upscale_filter(&mut self, _: TextureFilter) -> Result<()> {
        Ok(())
    }
    fn set_debug_flags(&mut self, flags: DebugFlags) {
        self.debug = flags;
    }
    fn debug_flags(&self) -> DebugFlags {
        self.debug
    }

    fn render<'frame, 'buffer>(
        &'frame mut self,
        target: &'frame mut Target<'buffer>,
        output_size: Size<i32, Physical>,
        transform: Transform,
    ) -> Result<VulkanFrame<'frame, 'buffer>>
    where
        'buffer: 'frame,
    {
        // `output_size` is the framebuffer's; the frame draws in the space
        // that the transform turns into it.
        let logical = transform.invert().transform_size(output_size);
        Ok(VulkanFrame {
            renderer: self,
            target,
            transform,
            placement: Placement::new(logical, transform),
            ops: Vec::new(),
            frosts: Vec::new(),
        })
    }

    fn wait(&mut self, sync: &SyncPoint) -> Result<()> {
        match sync.export() {
            Some(fence) => self.waits.push(fence),
            None => sync
                .wait()
                .map_err(|_| anyhow!("interrupted while waiting for a fence"))?,
        }
        Ok(())
    }

    fn cleanup_texture_cache(&mut self) -> Result<()> {
        Ok(self.retire()?)
    }
}

impl Bind<Dmabuf> for VulkanRenderer {
    fn bind<'a>(&mut self, target: &'a mut Dmabuf) -> Result<Target<'a>> {
        let key = target.weak();
        let texture = match self.targets.get(&key) {
            Some(texture) => texture.clone(),
            None => {
                let texture = Texture::import(&self.dev, target, true)?;
                self.dev
                    .pipelines
                    .warm(&self.dev.handle, texture.0.format)?;
                self.targets.insert(key, texture.clone());
                texture
            }
        };
        Ok(Target(texture, PhantomData))
    }
    fn supported_formats(&self) -> Option<FormatSet> {
        Some(self.dev.rendered.clone())
    }
}

impl Bind<Texture> for VulkanRenderer {
    fn bind<'a>(&mut self, target: &'a mut Texture) -> Result<Target<'a>> {
        Ok(Target(target.clone(), PhantomData))
    }
}

impl ImportDma for VulkanRenderer {
    fn dmabuf_formats(&self) -> FormatSet {
        self.dev.sampled.clone()
    }
    fn import_dmabuf(
        &mut self,
        dmabuf: &Dmabuf,
        _: Option<&[Rectangle<i32, Buffer>]>,
    ) -> Result<Texture> {
        let key = dmabuf.weak();
        if let Some(texture) = self.sampled.get(&key) {
            return Ok(texture.clone());
        }
        let texture = Texture::import(&self.dev, dmabuf, false)?;
        self.sampled.insert(key, texture.clone());
        Ok(texture)
    }
}
impl ImportDmaWl for VulkanRenderer {}

const MEMORY_FORMATS: [Fourcc; 8] = [
    Fourcc::Argb8888,
    Fourcc::Xrgb8888,
    Fourcc::Abgr8888,
    Fourcc::Xbgr8888,
    Fourcc::Abgr2101010,
    Fourcc::Xbgr2101010,
    Fourcc::Abgr16161616f,
    Fourcc::Xbgr16161616f,
];

impl ImportMem for VulkanRenderer {
    fn import_memory(
        &mut self,
        data: &[u8],
        code: Fourcc,
        size: Size<i32, Buffer>,
        _flipped: bool,
    ) -> Result<Texture> {
        let texture = Texture::picture(&self.dev, code, size)?;
        self.update_memory(&texture, data, Rectangle::from_size(size))?;
        Ok(texture)
    }

    /// Waits for frames that still read the texture. Clients in shared memory
    /// do not come here.
    fn update_memory(
        &mut self,
        texture: &Texture,
        data: &[u8],
        region: Rectangle<i32, Buffer>,
    ) -> Result<()> {
        let bytes = get_bpp(texture.0.code).context("unknown format")? / 8;
        let size = texture.size();
        let stride = size.w as usize * bytes;
        if data.len() < stride * size.h as usize {
            return Err(anyhow!("{} bytes for {size:?}", data.len()).into());
        }
        self.retire()?;
        while self.in_flight(texture) {
            std::thread::sleep(std::time::Duration::from_micros(200));
            self.retire()?;
        }
        // SAFETY: the length was checked and the texture is idle.
        unsafe { texture.write(data.as_ptr(), stride, bytes, &[region])? };
        Ok(())
    }

    fn mem_formats(&self) -> Box<dyn Iterator<Item = Fourcc>> {
        Box::new(MEMORY_FORMATS.into_iter())
    }
}

impl ImportMemWl for VulkanRenderer {
    fn import_shm_buffer(
        &mut self,
        buffer: &WlBuffer,
        surface: Option<&SurfaceData>,
        damage: &[Rectangle<i32, Buffer>],
    ) -> Result<Texture> {
        type Cache = Mutex<HashMap<ContextId<Texture>, Pictures>>;
        let mut cache = surface.map(|s| {
            s.data_map
                .get_or_insert_threadsafe(|| Arc::new(Cache::default()))
                .lock()
                .unwrap()
        });
        let copy = with_buffer_contents(buffer, |data, len, info| -> anyhow::Result<Texture> {
            let code = shm_format_to_fourcc(info.format)
                .filter(|code| MEMORY_FORMATS.contains(code) && format(*code).is_some())
                .with_context(|| format!("format {:?}", info.format))?;
            let bytes = get_bpp(code).context("unknown format")? / 8;
            let size: Size<i32, Buffer> = (info.width, info.height).into();
            let end = i64::from(info.offset)
                + i64::from(info.height - 1) * i64::from(info.stride)
                + i64::from(info.width) * bytes as i64;
            ensure!(
                info.offset >= 0 && info.stride > 0 && end <= len as i64,
                "the buffer is smaller than its picture"
            );
            self.retire()?;
            let mut alone = Pictures::default();
            let pictures = match &mut cache {
                Some(cache) => cache.entry(self.context.clone()).or_default(),
                None => &mut alone,
            };
            pictures
                .0
                .retain(|(t, _)| t.0.size == size && t.0.code == code);
            for (_, stale) in &mut pictures.0 {
                stale.extend_from_slice(damage);
                if stale.len() > PIECES {
                    *stale = vec![Rectangle::from_size(size)];
                }
            }
            let idle = pictures.0.iter().position(|(t, _)| !self.in_flight(t));
            let index = match idle {
                Some(index) => index,
                None => {
                    let texture = Texture::picture(&self.dev, code, size)?;
                    let whole = vec![Rectangle::from_size(size)];
                    pictures.0.push((texture, whole));
                    pictures.0.len() - 1
                }
            };
            let (texture, stale) = &mut pictures.0[index];
            let areas = std::mem::take(stale);
            let texture = texture.clone();
            // SAFETY: the offset and the size of the picture were checked
            // against the pool above, and no frame reads the texture.
            unsafe {
                let data = data.add(info.offset as usize);
                texture.write(data, info.stride as usize, bytes, &areas)?;
            }
            Ok(texture)
        });
        Ok(copy.map_err(|e| anyhow!("{e}"))??)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const ALL: [Transform; 8] = [
        Transform::Normal,
        Transform::_90,
        Transform::_180,
        Transform::_270,
        Transform::Flipped,
        Transform::Flipped90,
        Transform::Flipped180,
        Transform::Flipped270,
    ];

    #[test]
    fn placement_is_smithays_transform_and_has_an_inverse() {
        let logical: Size<i32, Physical> = (300, 200).into();
        for transform in ALL {
            let p = Placement::new(logical, transform);
            let r = Rectangle::new((10, 20).into(), (30, 50).into());
            // `transform_rect_in` turns the other way for quarter turns, as the
            // frame transform is applied to the picture and not to the screen.
            let [x, y, w, h] = p.rect(r);
            let size = transform.transform_size(logical);
            assert!(x >= 0. && y >= 0. && x + w <= size.w.into() && y + h <= size.h.into());
            let (bx, by) = p.back(p.point(17., 33.).0, p.point(17., 33.).1);
            assert_eq!((bx, by), (17., 33.), "{transform:?}");
        }
        let p = Placement::new(logical, Transform::_90);
        // The top left corner of a picture turned clockwise is at the right.
        assert_eq!(p.point(0., 0.), (200., 0.));
        assert_eq!(p.point(300., 0.), (200., 300.));
    }

    #[test]
    fn mapping_covers_the_source_in_every_orientation() {
        for transform in ALL {
            let map = Mapping {
                src: Rectangle::new((8., 16.).into(), (32., 64.).into()),
                dst: Rectangle::new((5, 7).into(), (90, 45).into()),
                texture: (128., 256.),
                transform,
                y_inverted: false,
            };
            let corners = [(5., 7.), (95., 7.), (5., 52.), (95., 52.)].map(|(x, y)| map.at(x, y));
            let (mut u, mut v) = (vec![], vec![]);
            for (a, b) in corners {
                u.push((a * 128.).round() as i32);
                v.push((b * 256.).round() as i32);
            }
            u.sort();
            v.sort();
            assert_eq!(u, [8, 8, 40, 40], "{transform:?}");
            assert_eq!(v, [16, 16, 80, 80], "{transform:?}");
        }
    }
}
