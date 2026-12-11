# Compose client surfaces and Slint layers in Smithay

**Status**: tested on the Framework desktop.

Smithay owns the output and the geometry of the client surface tree. It renders the tree from its current Wayland buffers and samples a transparent shell texture above it. A moving or newly committed client can therefore redraw while the shell texture stays cached. The shared scene function accepts a GLES target so a DRM backend can supply the phone's output later.

Slint's FemtoVG renderer rebinds its screen target during a frame. The public OpenGL interface on [upstream master at 493992d](https://github.com/slint-ui/slint/blob/493992dee393306d114c80d6ee4d17c9108b9957/internal/renderers/femtovg/opengl.rs) provides context and swap operations. To render into a compositor texture, the development shell applies a [small framebuffer patch](../patches/slint-femtovg-framebuffer.patch) to the locked upstream source. The optional `OpenGLInterface::take_framebuffer` hook transfers a framebuffer to FemtoVG's existing `set_screen_target`. Smithay owns the attached RGBA texture.

Slint runs on the compositor thread in a second EGL context sharing the compositor's GL objects. This isolates each renderer's GL state. The static bar uses one full GPU completion at initialization. A frequently updated shell layer will need explicit publication and retirement of GPU work before reusing its texture. Normal composition samples the texture on the GPU. Pixel readback is confined to the desktop checks.

Input and client commits independently request redraws. During a drag, the preview uses normalized displacement and a fixed destination size. The test client advances on Wayland frame callbacks. The current desktop output uses full damage and submits to the host compositor. The phone's direct scanout, damage tracking and touch-to-present timing each require a device test.
