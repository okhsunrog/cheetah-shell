//! Composition on Vulkan, beside the GLES one in `render`. It executes the same
//! paint plan. The phone uses it unless `CHEETAH_RENDERER=gles`.
//! Background and measurements: docs/vulkan-composition.md.
mod composition;
mod device;
mod image;
mod pipeline;
mod readback;
mod renderer;
mod shot;
mod skia;
mod sync;

pub use composition::Composition;
pub use device::Device;
pub use readback::Readback;
pub use renderer::VulkanRenderer;
pub use shot::Shots;
pub use {
    image::Texture,
    skia::{Canvas, Skia},
};
