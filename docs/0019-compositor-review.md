# Compositor review after the December 14 design discussion

## Recommendation

Keep the [single-process architecture](0005-shell-boundaries.md). The host
implementation now has enough separation to develop the mobile UX with
real clients and repeatable input. The next decision about threading
should depend on a device trace that attributes a missed frame to a
specific stage. The first release risk is native presentation and recovery.

The December 12 decision concerned process boundaries. The December 14
review concerned ownership *inside* the process. The [completion plan](0014-compositor-completion.md)
tracks the latter and distinguishes existing foundations from the changes
since `fdadc00`.

The December 14 history already contains task identity in `e95dd7a`,
shared shell geometry in `0911342`, the layout barrier in `847e0da`,
native fence budgeting in `f5ed625` and the event-driven service runtime
in `a38c302`. The remaining work included deciding gesture ownership,
restricting trusted protocols, removing I/O from the interaction path,
separating the paint plan from GLES and making frame behaviour observable.
The implementation keeps Smithay and Slint in the same executable.
The [host record](0014-compositor-completion.md#december-15-validation)
lists what passed and what each method establishes.

## Follow one interaction

1. A Wayland client commits a popup. [Protocol handlers](../src/server/xdg.rs)
   update its role, configure and grab. [Window topology](../src/server/windows.rs)
   groups transient windows. The [window manager](../src/wm.rs) preserves
   the task through a reorder. A newly mapped instance gets a fresh ID.
2. [Preparation](../src/runtime/frame.rs) selects the visible participants.
   A [layout transaction](0009-layout-transactions.md) can defer publishing
   incompatible geometry. Navigation may continue with available buffers.
3. [Shell geometry](../src/layout.rs) and [client placement](../src/snapshot.rs)
   form one snapshot. The [paint plan](../src/scene.rs) supplies both the
   Slint cache and the renderer. Drawing a texture never asks the window
   manager to advance a gesture. A covered scene excludes clients.
4. [Scheduling](../src/scheduler.rs) can publish changed input regions
   without acquiring a framebuffer. A visible hit overlay turns a region
   change into a pixel change. Otherwise the application can receive a
   callback without causing a swap.
5. [Submission](../src/runtime/submit.rs) selects an eligible primary
   buffer or executes the plan through [GLES](../src/render.rs).
   The [native transaction](0008-output-transactions.md) owns buffers
   until retirement. The [published frame](../src/presentation.rs)
   controls hit testing and accessibility. An accepted KMS request alone
   cannot confirm a lock.
6. A finger lands outside the menu. The [router](../src/input/router.rs)
   identifies the start of the sequence, and the [seat](../src/server/seat.rs)
   dismisses the grab. With no accepted target, another finger cannot
   choose a new recipient, and an edge swipe cannot send a second dismissal
   to the parent. The [popup regressions](../src/server/fixture/popups.rs)
   exercise both failures and a normal Back gesture over a client.

## What to preserve

- **One motion clock.** The compositor samples the deck and sheets.
  [Replay](0017-gesture-replay.md) controls that clock without changing
  Wayland timestamps or service deadlines. [Recognizer tests](../src/gesture/arena.rs)
  check ownership, cancellation and explicit handoff. Gesture feel remains
  adjustable. Do not turn the present spring curve into a golden trace.
- **A narrow render interface.** The renderer sees ordered geometry,
  effects, texture samples and selected client nodes. Protected rendering
  has no desktop paint plan. Keep shell-specific dimensions in layout or
  exported Slint properties. Test fractional edges and overscan transitions.
- **A responsive session.** [Session](../src/session.rs) coordinates UI
  delivery, actions, launch state and completed replies. [Services](0012-service-runtime.md)
  run on one Tokio current-thread runtime with blocking workers where
  needed. The event loop receives wakeups. Remaining periodic work includes
  wall-minute status refresh, visible memory gauges, sound and radio
  controls, network lists and battery readings while relevant. A service
  deadline does not in itself request a frame.
- **Multiple levels of evidence.** Pure Rust tests cover transitions and
  invariants. A real Wayland fixture controls commit and completion order.
  WLCS exercises a [defined subset](0016-wayland-conformance.md).
  Headless GLES checks pixels and readback. Weston and Sway exercise
  window-system integration. These tests fail for different reasons.

## Residual risks in priority order

1. **Hardware completion.** The local gs-decon source emits a normal
   event on its own flip timeout. Compositor-side recovery can resolve a
   missing event with a signalled CRTC fence and a drained event queue.
   It cannot independently verify the panel latch. Test the driver on
   both paths before relying on physical lock confirmation. Measure the
   per-commit cost of the optional output fence.
2. **Trusted clients.** Existing panel and locker processes need the new
   [private connection](0015-wayland-access.md). A swipe cover has no
   authentication. No locker is installed by default. The supervisor
   recovers a dead owner, but a live, hung locker may keep the device
   sealed. Verify a real authentication path and the recovery procedure
   before enabling it for everyday use. The private test bus also lacks a
   full accessibility session. Verify actual screen reader operation
   separately from geometry and focus tests.
3. **Latency and power.** The [timeline](0018-frame-inspection.md) shows
   CPU wall time and optional main-pass GPU duration separately. It
   excludes GPU work in other contexts. A test-mode readback, client
   generator or diagnostic overlay changes the workload. Measure the
   native session without overlays, then repeat with profiling to estimate
   the instrumentation cost. Check idle DRM requests independently.
4. **Snapshot lifetime.** Input geometry and commit identity are frozen.
   Import still runs synchronously before another Wayland dispatch.
   Parallel rendering would require immutable buffer ownership, explicit
   synchronization and a separate publication rule. A crash in embedded
   Slint still terminates the display server.
5. **Maintenance.** Pinned Smithay and Slint patches need review on
   dependency updates. Coverage deliberately errs on the side of keeping
   partially visible clients active. More aggressive occlusion, additional
   hardware planes and automatic refresh based on content cadence require
   workload evidence.

## Before device acceptance

Keep a known working system generation. Identify the running kernel and
installed executable, then follow the [device checklist](0014-compositor-completion.md#device-acceptance).
Record client, resolution, refresh policy, temperature and trace settings
for each comparison. Test a foreground client, a protected frame and a
return to direct scanout. Compare idle and interactive runs separately.
