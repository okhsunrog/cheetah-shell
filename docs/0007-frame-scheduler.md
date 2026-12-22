# Schedule output work from damage and presentation

[FrameScheduler](../src/scheduler.rs) owns the deadlines for one output. Input and Wayland handlers accumulate reasons independently during dispatch. The main loop merges them before sleeping and before deciding what to do. While the output is unavailable or a frame is in flight, it retains the requests and sets no display timer. Service deadlines are independent of frame scheduling. With no pending deadline the event loop waits indefinitely for input or a service event.

## When to submit

* Client commits and layout events ask the shell to rebuild the [snapshot](0006-frame-snapshots.md). Compare ordered surface identities, Smithay damage counters, source rectangles, scale, transform, placement and clip against the displayed snapshot. A change outside the selected trees leaves those values alone.
* If only the input map changed, publish it under the same frame number. This cannot complete a flip or acknowledge a session lock. A new lock, output reset or geometry change forces a frame even if the client list is empty.
* Shell changes and animation samples can also require a frame. The protected scene ignores changes to the underlying shell. An immersive client with no overlays leaves hidden status bar paints pending.
* Both paths make this decision before binding a scanout buffer, trying direct scanout or collecting presentation feedback. Buffer age tells the renderer how to repair a reused buffer after that decision.

A visible surface gets frame callbacks after successful submission. If a commit requests only a callback, one deadline based on the later of the previous callback batch and presentation lets the client continue. Another request is needed to arm it again. The timer never submits a frame. A skipped visible update discards outstanding presentation feedback. Only the DRM completion path reports a hardware presentation.

## Timing

After idle the first change can submit immediately. A continuing shell animation uses the latest completion, the current mode period and a moving estimate of frame readiness with a 1 ms margin. The previous animation sample bounds the deadline so that a busy client cannot postpone a gesture indefinitely. Nested mode uses host swap completion as an estimate. A launcher tile stops pulsing after expansion and waits for mapping or the launch timeout.

For native composition, retain the exported input fence with the accepted
frame until its matching DRM completion. [Fence timestamps](../src/phone/fence.rs)
come from Linux `SYNC_IOC_FILE_INFO`. A merged sync file is ready at the last
successful signal. Read up to four entries in one ioctl without an extra
fence wait. An unsupported export, an invalid status, a larger merge or a
timestamp outside the preparation-to-presentation interval falls back to
the CPU submission time.

The sample starts at scene preparation and ends at the later of CPU submission
and GPU readiness. For example, submission at 2 ms and a signal at 6 ms give
a 6 ms sample. Vblank wait is excluded. The predictor immediately raises the
budget on a slower sample and retains 75% of the previous estimate on a
faster one. The provisional 20 ms sample cap limits the influence of a stall.
The wakeup lead including margin never exceeds one refresh interval. Direct
scanout preserves the existing composition estimate. Invalidating the
scheduler clears pending timestamps and the estimate.

Automatic refresh is decided in [cadence.rs](../src/cadence.rs). Interaction, held touches, shell animation and rapid visible client updates (three within 50 ms) get 120 Hz and keep it for a two-second grace period. After that it depends on the picture:

* A stream of client updates, at least about six per second for a second, gets 60 Hz until it pauses for 180 ms. That is video at 24 to 60 fps. A stream that delivers no more than 66 updates in a second while the panel runs at 120 Hz stops counting as motion. A touch measures it again.
* A still picture, or a blinking cursor, stays in the 120 Hz mode if the panel lowers its own rate (LTPO), else it gets 60 Hz. The shell reads `idle_hz` of the panel's backlight device once at startup. On the Pixel 7 Pro a still home screen takes 189 mW in the 120 Hz mode with 10 Hz idle and about 235 mW at 60 Hz, and the first touch needs no mode change.

Fixed modes override automatic selection. The rate is looked up among the modes of the selected resolution. [Output transactions](0008-output-transactions.md) can apply refresh or color changes on the current framebuffer. A color change can itself cause a hardware frame.

## Verification and limits

Run the scheduler and snapshot tests with `cargo test --locked --bin cheetah-shell` and repeat with `--features phone`. The Weston check runs `frame-client --callback-only --pair`. The front window requests twelve callbacks while the other task changes buffers off screen. The trace must contain no additional scene submissions during that interval.

The snapshot filters clipped and provably covered content. See the
[visibility rules](0006-frame-snapshots.md#surface-commits-and-visibility).
A view or opacity change can expose a hidden commit without a new buffer.
The compositor does not compare the contents of two damaged buffers. Client content type remains future work.

On the phone, let refresh settle and choose an interval with unchanged indicators. Count all DRM atomic ioctls including TEST_ONLY and vblank waits, and compare deltas of gs-decon flips and frame_start. Expect zero compositor requests. Repeated frame starts with no flips can still come from the panel trigger in the driver. Also check the first flip after idle, rotation, DPMS resume and both transitions between 60 and 120 Hz. Nested checks cannot establish those results.

With a local DRM render node, exercise the ioctl on an exported sync object
without acquiring a display or changing a mode.

```sh
CHEETAH_TEST_RENDER_NODE=/dev/dri/renderD128 nix develop -c cargo test --locked --features phone --bin cheetah-shell read_exported_sync_file -- --ignored --nocapture
```

This checks the Linux interface only. On the Pixel, use
`CHEETAH_TRACE_FRAMES=1` to compare `ready_us` and `present_us` (absolute
monotonic times) with `budget_us` (a duration). Check missing fence samples,
missed vblanks, touch latency and power at both refresh rates before tuning.
