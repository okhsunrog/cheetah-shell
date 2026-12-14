# Submit one transaction per CRTC

The native backend uses Smithay for device discovery, libseat, the event source, GBM allocation, swapchain slots and DMA-BUF import. [Kms](../src/kms.rs) builds DRM requests for one DSI connector, one CRTC and its primary plane. It discovers property handles from the device and negotiates a linear render target with an opaque scanout format where needed. The swapchain has the pixel size of one mode. Refresh rates of that size share it. Another size takes new buffers, a new layout and a full repaint.

## Ownership and completion

[Output](../src/transaction.rs) stores the desired settings, up to one accepted transaction and the last confirmed state. [Phone](../src/phone.rs) collects desired settings even while KMS is busy. A composition or direct scanout can carry the pending CRTC changes. Between batches, any remaining property changes can use the current framebuffer. An unchanged output submits nothing.

| Change | Request | What completion publishes |
|---|---|---|
| Composition | GBM slot, source and destination, optional input fence | Frame number, scene, presentation feedback and any attached settings |
| Direct scanout | Imported primary FB, tested with its actual configuration | Same frame data with zero-copy feedback |
| Color or refresh alone | CRTC properties only | Applied settings, retaining the current buffer and input map |
| Resolution | Mode of the other size with a frame drawn for it, CRTC active | Frame data and the mode, releasing the last buffer of the old size |
| Power off | Detach plane and connector, clear ACTIVE and MODE_ID | Release scanout, forget applied color and mode |
| Wake or seat recovery | Enable with a freshly selected frame and full output state | Replacement buffer, scene and accepted settings |

A successful submission uses NONBLOCK and PAGE_FLIP_EVENT. Mode, resolution and power changes allow modesetting. TEST_ONLY validates a candidate without expecting a completion. A failed direct candidate falls back to rendering the same snapshot. The GPU path exports a fence or waits for rendering before submission. The primary plane on gs-decon lacks FB_DAMAGE_CLIPS. Damage and buffer age still matter for the renderer.

The transaction owns the replacement slot or imported framebuffer and client buffer until completion. The previous buffer stays pinned until replacement. Only a transaction carrying a real frame can advance [Presentation](../src/presentation.rs), report a client presentation or complete a lock frame. When settings change from A to B and back to A during a flip, the event confirms B. The next comparison requests A again.

## Resolution

The connector can list 1080 × 2340 next to 1440 × 3120. gs-decon switches between them on an active CRTC when one commit carries the new MODE_ID and a primary framebuffer of exactly that size. The plane does not scale. The pitch may be padded to any multiple of four bytes that holds the mode width. The same commit can change the refresh rate. A request without a frame keeps the mode, because the current framebuffer has the wrong size.

Phone follows the preference while nothing is in flight. It first lets the swapchain forget its buffers and destroys their EGL images. Only the buffer on the panel remains, held by its transaction. It allocates one buffer of the new size and validates it with the mode using TEST_ONLY. From then on Phone reports the new size, and the shell lays out and draws for it. Output plans Resize for the first frame because the target and the displayed mode differ in size. Completion publishes the mode and drops the old buffer. During the switch the compositor therefore holds one buffer of each size in the 92 MiB scanout pool, 26.8 MiB together. A client buffer of the new size can carry the switch as direct scanout.

The output scale is the display scale times mode width / 1440. Logical sizes and the touch viewport stay the same. libinput reports contacts as fractions of the panel. Popups, layer surfaces and the lock surface receive the new preferred scale together with the toplevel trees. No window or layer changes its logical size, so the [layout transaction](0009-layout-transactions.md) has nothing to wait for and the first frame of the new size follows at once.

A refused test changes nothing. The old size is restored in the swapchain before any frame is drawn. If the real commit is refused after a successful test, the frame is dropped without backoff, the swapchain returns to the displayed size and the next frame is drawn for it. In both cases the shell restores the preference and does not try that size again until the request changes. The preference file takes a new size only after the kernel has completed the switch.

The panel can still fail a size after the kernel accepted the commit. gs-decon then keeps the old size running with a black frame, sets the connector's link-status to BAD and sends a hotplug uevent. A udev monitor on the display device marks the connector for a check. Once no transaction is in flight and the switch has completed, Phone reads link-status. If it is BAD, the swapchain returns to the size that ran before the requested switch. The next frame carries that mode together with link-status GOOD on the connector, where the connector has the property. The kernel resets link-status only for legacy setCrtc, so an atomic client has to write it. The core accepts GOOD only while the state is BAD. The changed property makes the request a full modeset, and the panel may go through an off/on cycle. No other request writes it. If the kernel refuses the request with the property, the same frame is sent with the mode alone. The shell restores the preference as for a refusal and writes the previous size to the file again. When the return has completed, Phone reads link-status once more. GOOD ends the recovery. The way back is not recorded as a switch, so if the link is still BAD, or fails again, two sizes cannot alternate. It is logged and left alone. A session that started at a saved smaller size falls back to the native one. A completed switch also triggers one check in case the uevent arrived first. If the completion event of a switch goes missing, the [missing event recovery](#missing-event-recovery) retires the request and the next frame enables the selected size with both buffers pinned. The link check waits for that frame.

Waking and seat recovery enable the CRTC directly in the selected mode. If the panel does not start at a smaller size after the usual retries, the backend returns to the native size.

The output tests cover planning, refusal and reset of a switch, and that only the return from a failed link plans the link reset, once. The display tests cover mode selection and the link-status decision. The [Wayland fixture](../src/server/fixture/resolution.rs) switches the production server between both sizes and checks wl_output, the fractional scale, the configure size and a contact. `scripts/check-control` lays out and draws the whole shell with its clients for both sizes on the surfaceless test output. The KMS path itself has not yet run on the panel.

## Failures and reset

An ioctl rejection creates no pending event. An optional color change can be removed from a rejected request, then an optional refresh switch. This lets a protected frame proceed. Retries wait 50, 250 and 1000 ms, then stop until the target changes or state resets. Rejection of the primary request rolls back the unaccepted snapshot and resets buffer ages. Persistent failure of a required frame or power request returns a backend error.

## Missing event recovery

The DRM notifier identifies a CRTC, with no unique submission number.
Seat loss invalidates routing immediately. The outstanding slot remains
occupied until the old event arrives or the following recovery succeeds.

1. For each normal atomic commit, ask for a
   [CRTC output fence](https://docs.kernel.org/gpu/drm-kms.html#explicit-fencing-properties)
   when available. This is separate from the renderer's input fence.
   TEST_ONLY does not request one. An ioctl rejected with this optional
   property can retry without it. A successful retry disables that optional
   path for the rest of the session.
2. Ordinary events close the fence with no extra read. A pending transaction
   arms one watchdog deadline one second after acceptance. This is ten times
   the 100 ms timeout in the current gs-decon source. Probe again after two
   and then five more seconds on failure. Inactive seats do no probing.
3. Only a successful CRTC fence signal followed by a nonblocking read through
   EAGAIN on the same DRM event stream permits recovery. The compositor
   is the only reader, uses one CRTC and drains between calloop dispatches.
   Linux `drivers/gpu/drm/drm_file.c` holds `event_lock` while
   `drm_send_event_helper` signals the fence and enqueues the event.
   `drm_read` takes the same lock before deciding the queue is empty.
   Checking readiness with poll alone would leave a race.
4. Discard feedback, invalidate the snapshots, cancel input and request
   full output state. Keep the previous framebuffer and the unconfirmed
   candidate pinned until replacement or confirmed power-off. A second
   missing event during that recovery leaves the slot occupied. Missing
   fence support, an unsignalled fence or an unreadable queue can still
   stall the output. A later real event can complete the transaction.

Recovery never reports a presentation or confirms a lock. A separate
driver limitation remains. On the local 7.3.8 source,
`drivers/gpu/drm/google/gs-decon-main.c` sends the ordinary event on both
frame start and flip timeout. Neither that event nor its output fence
distinguishes a timeout from a physical latch. A stronger physical guarantee
requires a driver indication. Reading the requested mode cannot establish
the actual refresh rate.

## Color

The [DQE code](../src/dqe.rs) stages properties into the same request. The exported v1 profiles contain no gamma matrix. GS_GAMMA_MATRIX is cleared on full upload. The user matrix uses CTM. Natural supplies its own degamma, B-fast CGC and regamma tables. Unadjusted Adaptive keeps the original export with degamma bypassed.

For adjustments on encoded SDR input the shell assumes sRGB. Native pairs a 65-point decode curve with an encode curve. Adjusted Adaptive uses the decode curve and resamples its exported cube on a linear 17³ grid using tetrahedral interpolation, retaining the per-unit regamma table. This approximation can affect shadows and needs optical validation. Switching back restores the original profile. During device acquisition both profiles and the adjusted Adaptive grid are loaded into memory. After seat reacquisition a worker reloads them while the last set remains available. A changed export checksum requests new tables even if the profile name did not change. Brightness and the HBM lease remain with the backlight worker.

## Checks

Run the binary tests with and without `--features phone`. The output tests inject rejected commits, delayed events, in-flight reversals, seat loss, DPMS and a resolution switch that is accepted or refused. The desktop checks exercise [scheduling](0007-frame-scheduler.md) and composition.

For device acceptance set `CHEETAH_TRACE_FRAMES=1`. Compare `KMS atomic` records with driver statistics and all DRM ioctls. Check idle including TEST_ONLY, a color-only change on a static direct client, a combined frame and mode change, direct fallback, DPMS and seat recovery. Switch the resolution in both directions at 60 and 120 Hz, during direct scanout and before sleep, and compare CMA usage before, during and after. Check that the completion event still arrives when the panel fails a switch, and that the uevent leads back to the previous size with link-status GOOD. Verify calibration readback after wake and compare grey ramps on the panel. An ordinary framebuffer capture precedes DQE.


Also check the added cost of one optional sync_file per accepted request.
Instrument the missing-event path on a controlled device by dropping one
notification after its CRTC fence has signalled. Verify no synthetic
presentation, a new full frame and bounded buffer ownership. Repeat with
no out-fence support and a lost seat. Host tests use a state machine and a
local socket pair for the drain logic. The separate render-node test
exercises the sync_file ioctl. None of these checks submits an atomic
request to the phone.
