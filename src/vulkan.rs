//! Composition on Vulkan, beside the GLES one in `render`. It executes the same
//! paint plan. `CHEETAH_RENDERER=vulkan` selects it on the phone.
//! Background and measurements: docs/vulkan-composition.md.
mod compare;
mod composition;
mod device;
mod image;
mod pipeline;
mod renderer;
mod sync;

pub use compare::Comparison;
pub use composition::Composition;
pub use device::Device;
pub use renderer::VulkanRenderer;
