# Compose client surfaces and Slint layers in Smithay

**Status**: tested on the Framework desktop.

Smithay owns the output and the geometry of the client surface tree. It renders the tree from its current Wayland buffers and samples a transparent shell texture above it. A moving or newly committed client can therefore redraw while the shell texture stays cached. The shared scene function accepts a GLES target so a DRM backend can supply the phone's output later.

Slint 1.19.1 uses FemtoVG's screen target during a frame. FemtoVG rebinds that target internally, so binding a framebuffer before calling Slint is insufficient. Our local copy of the published renderer crate adds an optional `OpenGLInterface::take_framebuffer` hook. Its OpenGL constructor passes the returned framebuffer to FemtoVG's existing `set_screen_target`. FemtoVG takes ownership of that framebuffer. Smithay owns the attached RGBA texture. Upstream source for the crate is [Slint at 5d235f5](https://github.com/slint-ui/slint/tree/5d235f5fbf237c74d18c1c6af4dd1821fe46acd0/internal/renderers/femtovg). The change is confined to [opengl.rs](../vendor/femtovg-renderer/opengl.rs).

Slint runs on the compositor thread in a second EGL context sharing the compositor's GL objects. This isolates each renderer's GL state. The static bar uses one full GPU completion at initialization. A frequently updated shell layer will need explicit publication and retirement of GPU work before reusing its texture. Normal composition samples the texture on the GPU. Pixel readback is confined to the desktop checks.

Input and client commits independently request redraws. During a drag, the preview uses normalized displacement and a fixed destination size. The test client advances on Wayland frame callbacks. The current desktop output uses full damage and submits to the host compositor. The phone's direct scanout, damage tracking and touch-to-present timing each require a device test.
