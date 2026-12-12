# Submit one transaction per CRTC

The native backend uses Smithay for device discovery, libseat, the event source, GBM allocation, swapchain slots and DMA-BUF import. [Kms](../src/kms.rs) builds DRM requests for one DSI connector, one CRTC and its primary plane. It discovers property handles from the device. It accepts modes of the current pixel size and negotiates a linear render target with an opaque scanout format where needed. A different panel size would require a new swapchain, layout and full repaint.

## Ownership and completion

[Output](../src/transaction.rs) stores the desired settings, up to one accepted transaction and the last confirmed state. [Phone](../src/phone.rs) collects desired settings even while KMS is busy. A composition or direct scanout can carry the pending CRTC changes. Between batches, any remaining property changes can use the current framebuffer. An unchanged output submits nothing.

| Change | Request | What completion publishes |
|---|---|---|
| Composition | GBM slot, source and destination, optional input fence | Frame number, scene, presentation feedback and any attached settings |
| Direct scanout | Imported primary FB, tested with its actual configuration | Same frame data with zero-copy feedback |
| Color or refresh alone | CRTC properties only | Applied settings, retaining the current buffer and input map |
| Power off | Detach plane and connector, clear ACTIVE and MODE_ID | Release scanout, forget applied color and mode |
| Wake or seat recovery | Enable with a freshly selected frame and full output state | Replacement buffer, scene and accepted settings |

A successful submission uses NONBLOCK and PAGE_FLIP_EVENT. Mode and power changes allow modesetting. TEST_ONLY validates a candidate without expecting a completion. A failed direct candidate falls back to rendering the same snapshot. The GPU path exports a fence or waits for rendering before submission. The primary plane on gs-decon lacks FB_DAMAGE_CLIPS. Damage and buffer age still matter for the renderer.

The transaction owns the replacement slot or imported framebuffer and client buffer until completion. The previous buffer stays pinned until replacement. Only a transaction carrying a real frame can advance [Presentation](../src/presentation.rs), report a client presentation or complete a lock frame. When settings change from A to B and back to A during a flip, the event confirms B. The next comparison requests A again.

## Failures and reset

An ioctl rejection creates no pending event. An optional color change can be removed from a rejected request, then an optional refresh switch. This lets a protected frame proceed. Retries wait 50, 250 and 1000 ms, then stop until the target changes or state resets. Rejection of the primary request rolls back the unaccepted snapshot and resets buffer ages. Persistent failure of a required frame or power request returns a backend error.

The DRM notifier identifies the CRTC only. On seat loss the backend invalidates routing and retains any outstanding transaction until its old event arrives. That event cannot publish a scene. A missing event can stall the output. The driver can also deliver the ordinary event on a flip timeout. The compositor cannot distinguish that event from a successful latch or verify physical refresh by reading its requested mode. These constraints remain important for hardware lock confirmation and recovery.

## Color

The [DQE code](../src/dqe.rs) stages properties into the same request. The exported v1 profiles contain no gamma matrix. GS_GAMMA_MATRIX is cleared on full upload. The user matrix uses CTM. Natural supplies its own degamma, B-fast CGC and regamma tables. Unadjusted Adaptive keeps the original export with degamma bypassed.

For adjustments on encoded SDR input the shell assumes sRGB. Native pairs a 65-point decode curve with an encode curve. Adjusted Adaptive uses the decode curve and resamples its exported cube on a linear 17³ grid using tetrahedral interpolation, retaining the per-unit regamma table. This approximation can affect shadows and needs optical validation. Switching back restores the original profile. Profiles and the adjusted grid are cached in memory. Brightness and the HBM lease remain with the backlight worker.

## Checks

Run the binary tests with and without `--features phone`. The output tests inject rejected commits, delayed events, in-flight reversals, seat loss and DPMS. The desktop checks exercise [scheduling](0007-frame-scheduler.md) and composition.

For device acceptance set `CHEETAH_TRACE_FRAMES=1`. Compare `KMS atomic` records with driver statistics and all DRM ioctls. Check idle including TEST_ONLY, a color-only change on a static direct client, a combined frame and mode change, direct fallback, DPMS and seat recovery. Verify calibration readback after wake and compare grey ramps on the panel. An ordinary framebuffer capture precedes DQE.
