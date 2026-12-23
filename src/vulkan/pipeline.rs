//! One small program for each kind of layer. Nothing in a shader asks what the
//! layer is: a universal program costs this GPU five to eight times more
//! (docs/vulkan-composition.md).
use anyhow::Result;
use ash::{util::read_spv, vk};
use std::{collections::HashMap, io::Cursor, sync::Mutex};

#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub enum Program {
    Texture,
    Video,
    Solid,
    Card,
    Opening,
    Handle,
    Blur,
    Shrink,
    Grow,
    Glass,
    Frost,
    FrostEdge,
}

/// `shaders/push.glsl`. The programs' own arguments are in `a` and `b`.
#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct Push {
    pub rect: [f32; 4],
    pub uv: [f32; 4],
    pub uv_y: [f32; 2],
    pub target: [f32; 2],
    pub color: [f32; 4],
    pub a: [f32; 4],
    pub b: [f32; 4],
}

impl Push {
    pub fn bytes(&self) -> &[u8] {
        // SAFETY: plain floats without padding.
        unsafe { std::slice::from_raw_parts(std::ptr::from_ref(self).cast(), size_of::<Self>()) }
    }
}

const STAGES: vk::ShaderStageFlags = vk::ShaderStageFlags::from_raw(
    vk::ShaderStageFlags::VERTEX.as_raw() | vk::ShaderStageFlags::FRAGMENT.as_raw(),
);

pub struct Pipelines {
    set: vk::DescriptorSetLayout,
    pub layout: vk::PipelineLayout,
    pub linear: vk::Sampler,
    built: Mutex<HashMap<(Program, bool, vk::Format), vk::Pipeline>>,
}

macro_rules! spirv {
    ($name:literal) => {
        include_bytes!(concat!(env!("OUT_DIR"), "/", $name, ".spv"))
    };
}

impl Program {
    fn code(self) -> &'static [u8] {
        match self {
            Self::Texture => spirv!("texture.frag"),
            Self::Video => spirv!("video.frag"),
            Self::Solid => spirv!("solid.frag"),
            Self::Card => spirv!("card.frag"),
            Self::Opening => spirv!("opening.frag"),
            Self::Handle => spirv!("handle.frag"),
            Self::Blur => spirv!("blur.frag"),
            Self::Shrink => spirv!("shrink.frag"),
            Self::Grow => spirv!("grow.frag"),
            Self::Glass => spirv!("glass.frag"),
            Self::Frost => spirv!("frost.frag"),
            Self::FrostEdge => spirv!("frost_edge.frag"),
        }
    }
}

impl Pipelines {
    pub fn new(dev: &ash::Device) -> Result<Self> {
        // SAFETY: plain creation; the device destroys these before itself.
        unsafe {
            // The second is the colour plane of a video.
            let bindings = [0, 1].map(|binding| {
                vk::DescriptorSetLayoutBinding::default()
                    .binding(binding)
                    .descriptor_type(vk::DescriptorType::COMBINED_IMAGE_SAMPLER)
                    .descriptor_count(1)
                    .stage_flags(vk::ShaderStageFlags::FRAGMENT)
            });
            let set = dev.create_descriptor_set_layout(
                &vk::DescriptorSetLayoutCreateInfo::default()
                    .flags(vk::DescriptorSetLayoutCreateFlags::PUSH_DESCRIPTOR_KHR)
                    .bindings(&bindings),
                None,
            )?;
            let ranges = [vk::PushConstantRange {
                stage_flags: STAGES,
                offset: 0,
                size: size_of::<Push>() as u32,
            }];
            let layout = dev.create_pipeline_layout(
                &vk::PipelineLayoutCreateInfo::default()
                    .set_layouts(&[set])
                    .push_constant_ranges(&ranges),
                None,
            )?;
            let linear = dev.create_sampler(
                &vk::SamplerCreateInfo::default()
                    .mag_filter(vk::Filter::LINEAR)
                    .min_filter(vk::Filter::LINEAR)
                    .address_mode_u(vk::SamplerAddressMode::CLAMP_TO_EDGE)
                    .address_mode_v(vk::SamplerAddressMode::CLAMP_TO_EDGE),
                None,
            )?;
            Ok(Self {
                set,
                layout,
                linear,
                built: Mutex::default(),
            })
        }
    }

    pub fn push(&self, dev: &ash::Device, cmd: vk::CommandBuffer, push: &Push) {
        // SAFETY: the range of the layout; `cmd` is recording.
        unsafe { dev.cmd_push_constants(cmd, self.layout, STAGES, 0, push.bytes()) };
    }

    /// Built on first use. A pipeline takes 1-4 ms with a cold cache, so
    /// [`Self::warm`] builds the usual ones before the first frame.
    pub fn get(
        &self,
        dev: &ash::Device,
        program: Program,
        blend: bool,
        format: vk::Format,
    ) -> Result<vk::Pipeline> {
        let mut built = self.built.lock().unwrap();
        if let Some(pipeline) = built.get(&(program, blend, format)) {
            return Ok(*pipeline);
        }
        let pipeline = self.build(dev, program, blend, format)?;
        built.insert((program, blend, format), pipeline);
        Ok(pipeline)
    }

    pub fn warm(&self, dev: &ash::Device, format: vk::Format) -> Result<()> {
        use Program::*;
        for (program, blend) in [
            (Texture, true),
            (Texture, false),
            (Video, false),
            (Solid, true),
            (Solid, false),
            (Card, true),
            (Opening, true),
            (Handle, false),
            (Shrink, false),
            (Grow, false),
            (Glass, false),
            (Frost, false),
            (FrostEdge, true),
        ] {
            self.get(dev, program, blend, format)?;
        }
        Ok(())
    }

    fn build(
        &self,
        dev: &ash::Device,
        program: Program,
        blend: bool,
        format: vk::Format,
    ) -> Result<vk::Pipeline> {
        // SAFETY: valid create infos that live through the calls. The shader
        // modules may go as soon as the pipeline exists.
        unsafe {
            let module = |code: &[u8]| -> Result<vk::ShaderModule> {
                let words = read_spv(&mut Cursor::new(code))?;
                Ok(dev.create_shader_module(
                    &vk::ShaderModuleCreateInfo::default().code(&words),
                    None,
                )?)
            };
            let vertex = module(spirv!("quad.vert"))?;
            let fragment = module(program.code())?;
            let stage = |stage, module| {
                vk::PipelineShaderStageCreateInfo::default()
                    .stage(stage)
                    .module(module)
                    .name(c"main")
            };
            let stages = [
                stage(vk::ShaderStageFlags::VERTEX, vertex),
                stage(vk::ShaderStageFlags::FRAGMENT, fragment),
            ];
            let input = vk::PipelineVertexInputStateCreateInfo::default();
            let assembly = vk::PipelineInputAssemblyStateCreateInfo::default()
                .topology(vk::PrimitiveTopology::TRIANGLE_STRIP);
            let viewport = vk::PipelineViewportStateCreateInfo::default()
                .viewport_count(1)
                .scissor_count(1);
            let raster = vk::PipelineRasterizationStateCreateInfo::default().line_width(1.);
            let samples = vk::PipelineMultisampleStateCreateInfo::default()
                .rasterization_samples(vk::SampleCountFlags::TYPE_1);
            let over = vk::BlendFactor::ONE_MINUS_SRC_ALPHA;
            // With blending on the driver cannot drop the pixels under an
            // opaque layer, so opaque quads get a pipeline of their own.
            let attachments = [vk::PipelineColorBlendAttachmentState::default()
                .blend_enable(blend)
                .src_color_blend_factor(vk::BlendFactor::ONE)
                .dst_color_blend_factor(over)
                .src_alpha_blend_factor(vk::BlendFactor::ONE)
                .dst_alpha_blend_factor(over)
                .color_write_mask(vk::ColorComponentFlags::RGBA)];
            let blending =
                vk::PipelineColorBlendStateCreateInfo::default().attachments(&attachments);
            let dynamic = vk::PipelineDynamicStateCreateInfo::default()
                .dynamic_states(&[vk::DynamicState::VIEWPORT, vk::DynamicState::SCISSOR]);
            let formats = [format];
            let mut rendering =
                vk::PipelineRenderingCreateInfo::default().color_attachment_formats(&formats);
            let info = [vk::GraphicsPipelineCreateInfo::default()
                .stages(&stages)
                .vertex_input_state(&input)
                .input_assembly_state(&assembly)
                .viewport_state(&viewport)
                .rasterization_state(&raster)
                .multisample_state(&samples)
                .color_blend_state(&blending)
                .dynamic_state(&dynamic)
                .layout(self.layout)
                .push_next(&mut rendering)];
            let result = dev.create_graphics_pipelines(vk::PipelineCache::null(), &info, None);
            dev.destroy_shader_module(vertex, None);
            dev.destroy_shader_module(fragment, None);
            Ok(result.map_err(|(_, e)| e)?[0])
        }
    }

    /// SAFETY: the device is idle and nothing uses the pipelines again.
    pub unsafe fn destroy(&self, dev: &ash::Device) {
        unsafe {
            for (_, pipeline) in self.built.lock().unwrap().drain() {
                dev.destroy_pipeline(pipeline, None);
            }
            dev.destroy_sampler(self.linear, None);
            dev.destroy_pipeline_layout(self.layout, None);
            dev.destroy_descriptor_set_layout(self.set, None);
        }
    }
}
