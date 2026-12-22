//! What the benchmark and the scanout test share.
pub mod gpu;
pub mod output;
use anyhow::Result;
use ash::vk;
use gpu::{Gpu, Image, TARGET, color_range};

#[macro_export]
macro_rules! spirv {
    ($name:literal) => {
        include_bytes!(concat!(env!("OUT_DIR"), "/", $name, ".spv"))
    };
}

pub const W: f32 = TARGET.width as f32;
pub const H: f32 = TARGET.height as f32;
pub const ROUND: u32 = 1;

pub type Rect = [f32; 4];
pub const SCREEN: Rect = [0.0, 0.0, W, H];
pub const CARD: Rect = [220.0, 380.0, 1000.0, 2166.0];
pub const NEXT: Rect = [-820.0, 380.0, 1000.0, 2166.0];
pub const TEXT: Rect = [0.0, 2760.0, W, 300.0];
pub const RADIUS: f32 = 90.0;

#[repr(C)]
#[derive(Clone, Copy)]
pub struct Push {
    pub rect: Rect,
    pub uv: Rect,
    pub tint: Rect,
    pub shape: Rect,
    pub radius: f32,
    pub alpha: f32,
    pub flags: u32,
    pub saturation: f32,
    pub target: [f32; 2],
    pub texel: [f32; 2],
}

impl Push {
    pub fn new(rect: Rect) -> Self {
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
    pub fn part(self, rect: Rect) -> Self {
        let [x, y, w, h] = self.rect;
        let uv = [
            (rect[0] - x) / w,
            (rect[1] - y) / h,
            rect[2] / w,
            rect[3] / h,
        ];
        Self { rect, uv, ..self }
    }
    pub fn rounded(self) -> Self {
        Self {
            radius: RADIUS,
            flags: ROUND,
            ..self
        }
    }
    pub fn bytes(&self) -> &[u8] {
        unsafe { std::slice::from_raw_parts((self as *const Self).cast(), size_of::<Self>()) }
    }
    /// The same quad in the layout smithay-renderer-vulkan's shader reads.
    pub fn stock(&self) -> [u8; 236] {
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

pub struct Rec<'a> {
    pub gpu: &'a Gpu,
    pub cmd: vk::CommandBuffer,
    pub odd: bool,
}

impl Rec<'_> {
    pub fn barrier(&self, image: &Image, from: vk::ImageLayout, to: vk::ImageLayout) {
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

    pub fn begin(&self, target: &Image, load: vk::AttachmentLoadOp, depth: Option<&Image>) {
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

    pub fn end(&self) {
        unsafe { self.gpu.dev.cmd_end_rendering(self.cmd) }
    }

    pub fn bind(&self, point: vk::PipelineBindPoint, tex: &Image, storage: Option<&Image>) {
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

    pub fn push(&self, bytes: &[u8]) {
        let stages = vk::ShaderStageFlags::VERTEX
            | vk::ShaderStageFlags::FRAGMENT
            | vk::ShaderStageFlags::COMPUTE;
        unsafe {
            self.gpu
                .dev
                .cmd_push_constants(self.cmd, self.gpu.layout, stages, 0, bytes)
        };
    }

    pub fn draw(&self, pipeline: vk::Pipeline, tex: Option<&Image>, bytes: &[u8]) {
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
pub fn picture((width, height): (u32, u32), seed: u32, transparent: bool) -> Vec<u8> {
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

/// A picture in a texture of the GPU.
pub fn upload(gpu: &Gpu, size: (u32, u32), seed: u32, transparent: bool) -> Result<Image> {
    use vk::ImageLayout as L;
    let sampled = vk::ImageUsageFlags::SAMPLED | vk::ImageUsageFlags::TRANSFER_DST;
    let image = gpu.image(size, gpu::COLOR, sampled, vk::ImageTiling::OPTIMAL, true)?;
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
}
