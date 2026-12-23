# The Pixel session owns the DSI connector

Run `cheetah-shell --drm` in a local PAM login session with an active VT. The
`phone` Cargo feature enables this backend. With no backend argument the same
binary opens a nested window for desktop development.

On cheetah, libseat opens the gs-decon primary node through
`/dev/dri/by-path/platform-1c240000.display-controller-card`. Its card
number can change after a module reload. Both the shell and the frame
client follow this link. The compositor reads input through libinput on
the same seat. GBM allocates scanout buffers on the display
device. [Vulkan](vulkan-composition.md) draws into them. Without it, Mesa's
kmsro driver pairs that device with Panfrost for GLES. This avoids a second compositor and lets Smithay negotiate a common
format/modifier with the primary plane. CHEETAH_DRM_DEVICE overrides the
card path. Session pause suspends libinput and releases KMS. Resume resets
the swapchain. The swapchain has the size of the selected mode and is
rebuilt when [the resolution changes](0008-output-transactions.md#resolution).

Verified on the Pixel 7 Pro with Phoc and Phosh stopped: DSI-1 at
1440×3120, 120 Hz, Mesa 26.3.1, Mali-G710 MC7. A KMS capture of the
primary plane showed the home screen and five launcher icons.
