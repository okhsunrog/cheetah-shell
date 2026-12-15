# Coordinate visible clients during layout changes

A [layout transaction](../src/layout_transaction.rs) decides when to compose
a new scene after a fullscreen request or work area change. It runs before
[frame submission](0007-frame-scheduler.md). The [output transaction](0008-output-transactions.md)
continues to own scanout buffers and actual presentation.

## Protocol sequence

1. Advertise the new output geometry and arrange layer surfaces. Compute
   the work area combining all four insets. Configure XDG windows for
   that area and their requested fullscreen state.
2. Keep the latest layout configure serial for each affected window. An
   XDG acknowledgement alone leaves the window pending. On surface commit,
   check the serial applied by Smithay, including serial wraparound.
   A later configure such as activation may subsume an earlier resize.
3. For each mapped layer, compare the size requested by the
   [layer layout](../src/server/layers.rs) with the state applied on commit. This is a size
   check, not an XDG serial comparison. Buffer scale and viewporter allow
   the buffer dimensions to differ from the logical size.
4. Use the same card visibility rule as the [scene](0006-frame-snapshots.md).
   Include dialogs attached to visible roots. Unmapped and destroyed
   surfaces leave the transaction. An off-screen task cannot hold up the
   current view.
5. While waiting, flush clients and retain the redraw reasons. The event
   loop continues dispatching input and protocol requests. The last output
   remains on screen. Rotation invalidates incompatible input coordinates
   immediately. When the transaction finishes, build a single scene from
   current client state and submit it through the ordinary output path.

## Responsiveness and limits

The default budget is 300 ms of monotonic time from the first wait.
Replacing a pending resize keeps the existing deadline. A timer wakes the
loop even when the last client is silent and the test animation clock is
paused. At the deadline the compositor uses available buffers and logs
`layout deadline reached`. A later commit can still update the image.
The deadline never acknowledges a hardware flip or a session lock.

This batches composition on one output. Smithay still applies individual
client commits as they arrive. A matching commit may reuse a previous
buffer. During interactive navigation or sheet animation the compositor
may show intermediate client content to keep the gesture moving. The cover
and session lock do not wait for applications. A hidden task may need to
finish resizing when it becomes visible.

## Checks

Run `cargo test --locked --bin cheetah-shell layout_transaction` and
`cargo test --locked --bin cheetah-shell server::fixture` inside the Nix
development shell. The Wayland fixture reverses a fullscreen request and
delays a keyboard layer commit across rotation. The model tests cover
multiple participants, replacement serials, disappearing windows and timeout.

`scripts/check-control ARTIFACT_DIRECTORY` also rotates a static fullscreen
client started with `--levels --stall-resize`. It checks that normal clients
finish without a timeout and the silent one triggers exactly one fallback.
The headless output verifies compositor behavior only. Physical rotation,
the on-device keyboard and the Pixel scanout path need separate device tests.

## Exclusive zones

The layout places mapped exclusive layers before neutral layers. Single
edges and edges with both perpendicular anchors reserve space, including
the corresponding margin. Ambiguous corners reserve no space. Layers
with zone -1 use the entire output. Unmapping removes a reservation
immediately. A fresh initial commit triggers a new configure even when
the size is unchanged.

Convert logical insets from their respective physical edges to avoid
rounding away a pixel at fractional scale. Intersect the remaining
rectangle with the camera, status and navigation safe area. Edge-to-edge
removes the navigation inset only. An immersive client still respects
exclusive layers. The resulting client area drives XDG sizing, live card
placement, clipping and input. Shell controls keep panel coordinates.
