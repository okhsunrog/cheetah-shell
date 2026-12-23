//! The little Vulkan the benchmark needs: a device, images and pipelines.
use anyhow::{Context, Result};
use ash::{ext, khr, vk};
use std::{ffi::CStr, io::Cursor};

pub const TARGET: vk::Extent2D = vk::Extent2D {
    width: 1440,
    height: 3120,
};
pub const COLOR: vk::Format = vk::Format::R8G8B8A8_UNORM;

pub struct Gpu {
    _entry: ash::Entry,
    _instance: ash::Instance,
    pub dev: ash::Device,
    pub push: khr::push_descriptor::Device,
    layout2: khr::maintenance5::Device,
    memory_fd: khr::external_memory_fd::Device,
    semaphore_fd: khr::external_semaphore_fd::Device,
    exec: khr::pipeline_executable_properties::Device,
    memory: vk::PhysicalDeviceMemoryProperties,
    pub queue: vk::Queue,
    pub pool: vk::CommandPool,
    pub sampler: vk::Sampler,
    pub layout: vk::PipelineLayout,
    pub period: f64,
}

pub struct Image {
    pub image: vk::Image,
    pub view: vk::ImageView,
    pub extent: vk::Extent2D,
    pub compression: String,
    /// Other pixels for every second frame, so that no frame repeats.
    pub twin: Option<Box<Image>>,
}

pub struct PipelineSpec<'a> {
    pub name: &'a str,
    pub vertex: &'a [u8],
    pub fragment: &'a [u8],
    pub features: Option<u32>,
    pub blend: bool,
    /// Depth of the quad, written and tested front to back.
    pub depth: Option<f32>,
}

pub fn color_range() -> vk::ImageSubresourceRange {
    range(vk::ImageAspectFlags::COLOR)
}
pub fn range(aspect_mask: vk::ImageAspectFlags) -> vk::ImageSubresourceRange {
    vk::ImageSubresourceRange {
        aspect_mask,
        level_count: 1,
        layer_count: 1,
        ..Default::default()
    }
}

impl Gpu {
    pub fn new() -> Result<Self> {
        unsafe {
            let entry = ash::Entry::load()?;
            let app = vk::ApplicationInfo::default().api_version(vk::API_VERSION_1_3);
            let instance = entry.create_instance(
                &vk::InstanceCreateInfo::default().application_info(&app),
                None,
            )?;
            let physical = instance
                .enumerate_physical_devices()?
                .into_iter()
                .find(|p| {
                    instance.get_physical_device_properties(*p).device_type
                        != vk::PhysicalDeviceType::CPU
                })
                .context("no hardware Vulkan device")?;
            let props = instance.get_physical_device_properties(physical);
            println!(
                "# device {}",
                CStr::from_ptr(props.device_name.as_ptr()).to_string_lossy()
            );
            let extensions = [
                khr::push_descriptor::NAME,
                khr::maintenance5::NAME,
                khr::pipeline_executable_properties::NAME,
                ext::image_compression_control::NAME,
                ext::shader_tile_image::NAME,
                ext::image_drm_format_modifier::NAME,
                ext::external_memory_dma_buf::NAME,
                ext::queue_family_foreign::NAME,
                khr::external_memory_fd::NAME,
                khr::external_semaphore_fd::NAME,
            ]
            .map(CStr::as_ptr);
            let queues = [vk::DeviceQueueCreateInfo::default().queue_priorities(&[1.0])];
            let mut v13 = vk::PhysicalDeviceVulkan13Features::default()
                .dynamic_rendering(true)
                .synchronization2(true);
            let mut m5 = vk::PhysicalDeviceMaintenance5FeaturesKHR::default().maintenance5(true);
            let mut stats = vk::PhysicalDevicePipelineExecutablePropertiesFeaturesKHR::default()
                .pipeline_executable_info(true);
            let mut compression = vk::PhysicalDeviceImageCompressionControlFeaturesEXT::default()
                .image_compression_control(true);
            let mut tile = vk::PhysicalDeviceShaderTileImageFeaturesEXT::default()
                .shader_tile_image_color_read_access(true);
            let dev = instance.create_device(
                physical,
                &vk::DeviceCreateInfo::default()
                    .queue_create_infos(&queues)
                    .enabled_extension_names(&extensions)
                    .push_next(&mut v13)
                    .push_next(&mut m5)
                    .push_next(&mut stats)
                    .push_next(&mut compression)
                    .push_next(&mut tile),
                None,
            )?;
            let push = khr::push_descriptor::Device::new(&instance, &dev);
            let layout2 = khr::maintenance5::Device::new(&instance, &dev);
            let memory_fd = khr::external_memory_fd::Device::new(&instance, &dev);
            let semaphore_fd = khr::external_semaphore_fd::Device::new(&instance, &dev);
            let exec = khr::pipeline_executable_properties::Device::new(&instance, &dev);
            let sampler = dev.create_sampler(
                &vk::SamplerCreateInfo::default()
                    .mag_filter(vk::Filter::LINEAR)
                    .min_filter(vk::Filter::LINEAR)
                    .address_mode_u(vk::SamplerAddressMode::CLAMP_TO_EDGE)
                    .address_mode_v(vk::SamplerAddressMode::CLAMP_TO_EDGE),
                None,
            )?;
            let stage = vk::ShaderStageFlags::FRAGMENT | vk::ShaderStageFlags::COMPUTE;
            let bindings = [
                vk::DescriptorSetLayoutBinding::default()
                    .binding(0)
                    .descriptor_type(vk::DescriptorType::COMBINED_IMAGE_SAMPLER)
                    .descriptor_count(1)
                    .stage_flags(stage),
                vk::DescriptorSetLayoutBinding::default()
                    .binding(1)
                    .descriptor_type(vk::DescriptorType::STORAGE_IMAGE)
                    .descriptor_count(1)
                    .stage_flags(vk::ShaderStageFlags::COMPUTE),
            ];
            let set = dev.create_descriptor_set_layout(
                &vk::DescriptorSetLayoutCreateInfo::default()
                    .flags(vk::DescriptorSetLayoutCreateFlags::PUSH_DESCRIPTOR_KHR)
                    .bindings(&bindings),
                None,
            )?;
            let sets = [set];
            let ranges = [vk::PushConstantRange::default()
                .stage_flags(vk::ShaderStageFlags::VERTEX | stage)
                .size(236)];
            let layout = dev.create_pipeline_layout(
                &vk::PipelineLayoutCreateInfo::default()
                    .set_layouts(&sets)
                    .push_constant_ranges(&ranges),
                None,
            )?;
            let pool = dev.create_command_pool(
                &vk::CommandPoolCreateInfo::default()
                    .flags(vk::CommandPoolCreateFlags::RESET_COMMAND_BUFFER),
                None,
            )?;
            let queue = dev.get_device_queue(0, 0);
            Ok(Self {
                memory: instance.get_physical_device_memory_properties(physical),
                _entry: entry,
                _instance: instance,
                push,
                layout2,
                memory_fd,
                semaphore_fd,
                exec,
                queue,
                pool,
                sampler,
                layout,
                period: props.limits.timestamp_period as f64,
                dev,
            })
        }
    }

    fn allocate(
        &self,
        need: vk::MemoryRequirements,
        flags: vk::MemoryPropertyFlags,
    ) -> Result<vk::DeviceMemory> {
        let index = (0..self.memory.memory_type_count)
            .find(|i| {
                need.memory_type_bits & (1 << i) != 0
                    && self.memory.memory_types[*i as usize]
                        .property_flags
                        .contains(flags)
            })
            .context("no memory type")?;
        let info = vk::MemoryAllocateInfo::default()
            .allocation_size(need.size)
            .memory_type_index(index);
        Ok(unsafe { self.dev.allocate_memory(&info, None)? })
    }

    /// Memory of a DMA-BUF for one image. Vulkan takes the descriptor.
    pub fn import(&self, image: vk::Image, fd: i32) -> Result<vk::DeviceMemory> {
        let handle = vk::ExternalMemoryHandleTypeFlags::DMA_BUF_EXT;
        unsafe {
            let mut properties = vk::MemoryFdPropertiesKHR::default();
            self.memory_fd
                .get_memory_fd_properties(handle, fd, &mut properties)?;
            let need = self.dev.get_image_memory_requirements(image);
            let index = (need.memory_type_bits & properties.memory_type_bits).trailing_zeros();
            let mut import = vk::ImportMemoryFdInfoKHR::default()
                .handle_type(handle)
                .fd(fd);
            let mut dedicated = vk::MemoryDedicatedAllocateInfo::default().image(image);
            Ok(self.dev.allocate_memory(
                &vk::MemoryAllocateInfo::default()
                    .allocation_size(need.size)
                    .memory_type_index(index)
                    .push_next(&mut import)
                    .push_next(&mut dedicated),
                None,
            )?)
        }
    }

    /// A semaphore whose signal can leave Vulkan as a sync_file.
    pub fn exportable_semaphore(&self) -> Result<vk::Semaphore> {
        let mut export = vk::ExportSemaphoreCreateInfo::default()
            .handle_types(vk::ExternalSemaphoreHandleTypeFlags::SYNC_FD);
        Ok(unsafe {
            self.dev.create_semaphore(
                &vk::SemaphoreCreateInfo::default().push_next(&mut export),
                None,
            )?
        })
    }

    pub fn sync_file(&self, semaphore: vk::Semaphore) -> Result<std::os::fd::OwnedFd> {
        use std::os::fd::FromRawFd;
        let info = vk::SemaphoreGetFdInfoKHR::default()
            .semaphore(semaphore)
            .handle_type(vk::ExternalSemaphoreHandleTypeFlags::SYNC_FD);
        Ok(
            unsafe {
                std::os::fd::OwnedFd::from_raw_fd(self.semaphore_fd.get_semaphore_fd(&info)?)
            },
        )
    }

    /// A host visible buffer mapped for the life of the process.
    pub fn buffer(&self, size: usize) -> Result<(vk::Buffer, *mut u8)> {
        unsafe {
            let buffer = self.dev.create_buffer(
                &vk::BufferCreateInfo::default()
                    .size(size as u64)
                    .usage(vk::BufferUsageFlags::TRANSFER_SRC | vk::BufferUsageFlags::TRANSFER_DST),
                None,
            )?;
            let memory = self.allocate(
                self.dev.get_buffer_memory_requirements(buffer),
                vk::MemoryPropertyFlags::HOST_VISIBLE | vk::MemoryPropertyFlags::HOST_COHERENT,
            )?;
            self.dev.bind_buffer_memory(buffer, memory, 0)?;
            let data =
                self.dev
                    .map_memory(memory, 0, vk::WHOLE_SIZE, vk::MemoryMapFlags::empty())?;
            Ok((buffer, data.cast()))
        }
    }

    pub fn image(
        &self,
        (width, height): (u32, u32),
        format: vk::Format,
        usage: vk::ImageUsageFlags,
        tiling: vk::ImageTiling,
        compress: bool,
    ) -> Result<Image> {
        let extent = vk::Extent2D { width, height };
        unsafe {
            let mut control = vk::ImageCompressionControlEXT::default().flags(if compress {
                vk::ImageCompressionFlagsEXT::DEFAULT
            } else {
                vk::ImageCompressionFlagsEXT::DISABLED
            });
            let image = self.dev.create_image(
                &vk::ImageCreateInfo::default()
                    .image_type(vk::ImageType::TYPE_2D)
                    .format(format)
                    .extent(extent.into())
                    .mip_levels(1)
                    .array_layers(1)
                    .samples(vk::SampleCountFlags::TYPE_1)
                    .tiling(tiling)
                    .usage(usage)
                    .push_next(&mut control),
                None,
            )?;
            let memory = self.allocate(
                self.dev.get_image_memory_requirements(image),
                vk::MemoryPropertyFlags::DEVICE_LOCAL,
            )?;
            self.dev.bind_image_memory(image, memory, 0)?;
            let aspect = if usage.contains(vk::ImageUsageFlags::DEPTH_STENCIL_ATTACHMENT) {
                vk::ImageAspectFlags::DEPTH
            } else {
                vk::ImageAspectFlags::COLOR
            };
            let view = self.dev.create_image_view(
                &vk::ImageViewCreateInfo::default()
                    .image(image)
                    .view_type(vk::ImageViewType::TYPE_2D)
                    .format(format)
                    .subresource_range(range(aspect)),
                None,
            )?;
            let mut applied = vk::ImageCompressionPropertiesEXT::default();
            let mut layout = vk::SubresourceLayout2KHR::default().push_next(&mut applied);
            let sub = vk::ImageSubresource2KHR::default().image_subresource(vk::ImageSubresource {
                aspect_mask: aspect,
                mip_level: 0,
                array_layer: 0,
            });
            self.layout2
                .get_image_subresource_layout2(image, &sub, &mut layout);
            let compression = format!("{:?}", applied.image_compression_flags);
            Ok(Image {
                image,
                view,
                extent,
                compression,
                twin: None,
            })
        }
    }

    pub fn module(&self, spirv: &[u8]) -> Result<vk::ShaderModule> {
        let code = ash::util::read_spv(&mut Cursor::new(spirv))?;
        Ok(unsafe {
            self.dev
                .create_shader_module(&vk::ShaderModuleCreateInfo::default().code(&code), None)?
        })
    }

    pub fn compute(&self, name: &str, spirv: &[u8]) -> Result<vk::Pipeline> {
        unsafe {
            let stage = vk::PipelineShaderStageCreateInfo::default()
                .stage(vk::ShaderStageFlags::COMPUTE)
                .module(self.module(spirv)?)
                .name(c"main");
            let info = [vk::ComputePipelineCreateInfo::default()
                .flags(vk::PipelineCreateFlags::CAPTURE_STATISTICS_KHR)
                .stage(stage)
                .layout(self.layout)];
            let pipeline = self
                .dev
                .create_compute_pipelines(vk::PipelineCache::null(), &info, None)
                .map_err(|e| e.1)?[0];
            self.statistics(name, pipeline)?;
            Ok(pipeline)
        }
    }

    pub fn pipeline(&self, spec: &PipelineSpec) -> Result<vk::Pipeline> {
        unsafe {
            let started = std::time::Instant::now();
            let features = spec.features.unwrap_or(0).to_ne_bytes();
            let entry = [vk::SpecializationMapEntry {
                constant_id: 0,
                offset: 0,
                size: 4,
            }];
            let fragment_spec = vk::SpecializationInfo::default()
                .map_entries(&entry)
                .data(&features);
            let depth = spec.depth.unwrap_or(0.0).to_ne_bytes();
            let entry = [vk::SpecializationMapEntry {
                constant_id: 1,
                offset: 0,
                size: 4,
            }];
            let vertex_spec = vk::SpecializationInfo::default()
                .map_entries(&entry)
                .data(&depth);
            let mut stages = [
                vk::PipelineShaderStageCreateInfo::default()
                    .stage(vk::ShaderStageFlags::VERTEX)
                    .module(self.module(spec.vertex)?)
                    .name(c"main"),
                vk::PipelineShaderStageCreateInfo::default()
                    .stage(vk::ShaderStageFlags::FRAGMENT)
                    .module(self.module(spec.fragment)?)
                    .name(c"main"),
            ];
            if spec.depth.is_some() {
                stages[0] = stages[0].specialization_info(&vertex_spec);
            }
            if spec.features.is_some() {
                stages[1] = stages[1].specialization_info(&fragment_spec);
            }
            let input = vk::PipelineVertexInputStateCreateInfo::default();
            let assembly = vk::PipelineInputAssemblyStateCreateInfo::default()
                .topology(vk::PrimitiveTopology::TRIANGLE_STRIP);
            let viewport = vk::PipelineViewportStateCreateInfo::default()
                .viewport_count(1)
                .scissor_count(1);
            let raster = vk::PipelineRasterizationStateCreateInfo::default().line_width(1.0);
            let samples = vk::PipelineMultisampleStateCreateInfo::default()
                .rasterization_samples(vk::SampleCountFlags::TYPE_1);
            let depth_state = vk::PipelineDepthStencilStateCreateInfo::default()
                .depth_test_enable(spec.depth.is_some())
                .depth_write_enable(spec.depth.is_some())
                .depth_compare_op(vk::CompareOp::LESS);
            let over = vk::BlendFactor::ONE_MINUS_SRC_ALPHA;
            let attachments = [vk::PipelineColorBlendAttachmentState::default()
                .blend_enable(spec.blend)
                .src_color_blend_factor(vk::BlendFactor::ONE)
                .dst_color_blend_factor(over)
                .src_alpha_blend_factor(vk::BlendFactor::ONE)
                .dst_alpha_blend_factor(over)
                .color_write_mask(vk::ColorComponentFlags::RGBA)];
            let blend = vk::PipelineColorBlendStateCreateInfo::default().attachments(&attachments);
            let dynamic = vk::PipelineDynamicStateCreateInfo::default()
                .dynamic_states(&[vk::DynamicState::VIEWPORT, vk::DynamicState::SCISSOR]);
            let formats = [COLOR];
            let mut rendering =
                vk::PipelineRenderingCreateInfo::default().color_attachment_formats(&formats);
            if spec.depth.is_some() {
                rendering = rendering.depth_attachment_format(vk::Format::D16_UNORM);
            }
            let info = [vk::GraphicsPipelineCreateInfo::default()
                .flags(vk::PipelineCreateFlags::CAPTURE_STATISTICS_KHR)
                .stages(&stages)
                .vertex_input_state(&input)
                .input_assembly_state(&assembly)
                .viewport_state(&viewport)
                .rasterization_state(&raster)
                .multisample_state(&samples)
                .depth_stencil_state(&depth_state)
                .color_blend_state(&blend)
                .dynamic_state(&dynamic)
                .layout(self.layout)
                .push_next(&mut rendering)];
            let pipeline = self
                .dev
                .create_graphics_pipelines(vk::PipelineCache::null(), &info, None)
                .map_err(|e| e.1)?[0];
            println!(
                "# pipeline {} built in {} us",
                spec.name,
                started.elapsed().as_micros()
            );
            self.statistics(spec.name, pipeline)?;
            Ok(pipeline)
        }
    }

    /// What the shader compiler reports for the last stage of a pipeline.
    fn statistics(&self, name: &str, pipeline: vk::Pipeline) -> Result<()> {
        unsafe {
            let info = vk::PipelineInfoKHR::default().pipeline(pipeline);
            let all = self.exec.get_pipeline_executable_properties(&info)?;
            for (index, one) in all.iter().enumerate() {
                if one.stages.contains(vk::ShaderStageFlags::VERTEX) {
                    continue;
                }
                let info = vk::PipelineExecutableInfoKHR::default()
                    .pipeline(pipeline)
                    .executable_index(index as u32);
                let stats = self.exec.get_pipeline_executable_statistics(&info)?;
                let text: Vec<_> = stats
                    .iter()
                    .map(|s| {
                        let key = CStr::from_ptr(s.name.as_ptr()).to_string_lossy();
                        match s.format {
                            vk::PipelineExecutableStatisticFormatKHR::FLOAT64 => {
                                format!("{key}={:.3}", s.value.f64)
                            }
                            _ => format!("{key}={}", s.value.u64),
                        }
                    })
                    .collect();
                println!("# shader {name}: {}", text.join(", "));
            }
        }
        Ok(())
    }

    pub fn once(&self, record: impl FnOnce(vk::CommandBuffer)) -> Result<()> {
        unsafe {
            let info = vk::CommandBufferAllocateInfo::default()
                .command_pool(self.pool)
                .command_buffer_count(1);
            let cmd = self.dev.allocate_command_buffers(&info)?;
            self.dev
                .begin_command_buffer(cmd[0], &vk::CommandBufferBeginInfo::default())?;
            record(cmd[0]);
            self.dev.end_command_buffer(cmd[0])?;
            self.dev.queue_submit(
                self.queue,
                &[vk::SubmitInfo::default().command_buffers(&cmd)],
                vk::Fence::null(),
            )?;
            self.dev.queue_wait_idle(self.queue)?;
            self.dev.free_command_buffers(self.pool, &cmd);
            Ok(())
        }
    }
}
