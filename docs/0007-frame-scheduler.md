# Schedule output work from damage and presentation

[FrameScheduler](../src/scheduler.rs) owns the deadlines for one output. Input and Wayland handlers accumulate reasons independently during dispatch. The main loop merges them before sleeping and before deciding what to do. While the output is unavailable or a frame is in flight, it retains the requests and sets no display timer. Service timers such as the status check still run.

## When to submit

* Client commits and layout events ask the shell to rebuild the [snapshot](0006-frame-snapshots.md). Compare ordered surface identities, Smithay damage counters, source rectangles, scale, transform, placement and clip against the displayed snapshot. A change outside the selected trees leaves those values alone.
* If only the input map changed, publish it under the same frame number. This cannot complete a flip or acknowledge a session lock. A new lock, output reset or mode change forces a frame even if the client list is empty.
* Shell changes and animation samples can also require a frame. The protected scene ignores changes to the underlying shell. An immersive client with no overlays leaves hidden status bar paints pending.
* Both paths make this decision before binding a scanout buffer, trying direct scanout or collecting presentation feedback. Buffer age tells the renderer how to repair a reused buffer after that decision.

A visible surface gets frame callbacks after successful submission. If a commit requests only a callback, one deadline based on the later of the previous callback batch and presentation lets the client continue. Another request is needed to arm it again. The timer never submits a frame. A skipped visible update discards outstanding presentation feedback. Only the DRM completion path reports a hardware presentation.

## Timing

After idle the first change can submit immediately. A continuing shell animation uses the latest completion, the current mode period and a moving estimate of CPU preparation time with a 1 ms margin. The previous animation sample bounds the deadline so that a busy client cannot postpone a gesture indefinitely. Nested mode uses host swap completion as an estimate. A launcher tile stops pulsing after expansion and waits for mapping or the launch timeout.

Automatic refresh requests 120 Hz during interaction, held touches, shell animation and rapid visible client updates, then 60 Hz after a two-second grace period. Until content hints are available, three visible client changes within 50 ms count as motion. This can also boost a 60 fps video. Fixed modes override automatic selection. Failed mode tests are suppressed until the target changes or the backend resumes. The panel and kernel handle LTPO. Color programming remains an independent, cached operation and can itself cause a hardware frame.

## Verification and limits

Run the scheduler and snapshot tests with `cargo test --locked --bin cheetah-shell` and repeat with `--features phone`. The Weston check runs `frame-client --callback-only --pair`. The front window requests twelve callbacks while the other task changes buffers off screen. The trace must contain no additional scene submissions during that interval.

The snapshot tracks trees selected by shell policy. It does not compute arbitrary opaque occlusion within a tree or infer that two damaged buffers contain identical pixels. Client content type and cadence matching remain future work.

On the phone, let refresh settle and choose an interval with unchanged indicators. Count all DRM atomic ioctls including TEST_ONLY and vblank waits, and compare deltas of gs-decon flips and frame_start. Expect zero compositor requests. Repeated frame starts with no flips can still come from the panel trigger in the driver. Also check the first flip after idle, rotation, DPMS resume and both transitions between 60 and 120 Hz. Nested checks cannot establish those results.
