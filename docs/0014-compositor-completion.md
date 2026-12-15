# Compositor rework and acceptance

Baseline: `fdadc00`. The [single-process decision](0005-shell-boundaries.md)
stands. One compositor thread owns policy, seat, motion, scene and output.
The service runtime handles blocking work. A gesture never waits for a
client round trip. The same decisions run on native, nested and headless
outputs.

## Host work

- [ ] **Wayland clients.** Assign access when accepting a connection. Keep
  the internal editor and keyboard separate from desktop clients. Support
  restricted connections via security-context-v1. Check advertised globals
  and listener lifetime with real Wayland clients.
- [ ] **Protocol and seat.** Separate protocol adapters from window
  topology, geometry and input delivery. Exercise mapping, transient
  dialogs, popup grabs, focus loss, activation and the lock boundary with
  the display server. A stale event must never target a replacement task.
- [ ] **Frame lifecycle.** Audit which committed surfaces a frame uses.
  Check callbacks, presentation, input-only changes, lock frames and
  delayed or rejected output. Exercise hidden commits, viewport and
  subsurface changes, layout deadlines and display invalidation.
- [ ] **Services.** Move interactive preference persistence, pin changes
  and application startup off the compositor thread. Preserve ordering,
  report failures and check shutdown. Keep UI objects on their owner thread.
- [ ] **Reproduction and inspection.** Make input and timing regressions
  reproducible with a standalone test display. Expose useful scheduling
  and presentation evidence without enabling control on the native session.
  Prefer assertions about invariants over prescribing animation curves.
- [ ] **Acceptance.** Provide one host entry point for formatting, lint,
  both feature sets, isolated service tests and graphical checks. Verify
  the packaged ARM64 binaries, document measurable limits and audit
  remaining production paths.

## Existing foundations

| Owner | Contract |
| --- | --- |
| [Window manager](../src/wm.rs) | Stable task identity across reorder, dismissal and remap |
| [Input](0013-input-routing.md) | Press target, slot ownership, recognition, release and cancellation |
| [Snapshot](0006-frame-snapshots.md) | Shared placement for drawing, hit testing and accessibility |
| [Layout](0009-layout-transactions.md) | Bounded configure/commit wait shared by visible participants |
| [Scheduler](0007-frame-scheduler.md) | Idle, callback-only and prepare decisions |
| [Renderer](0011-slint-textures.md) | Visible tiles, scroll reuse and damage history |
| [Output](0008-output-transactions.md) | One in-flight atomic operation and matching completion |
| [Runtime](0010-runtime.md) | Event dispatch, preparation, submission and probes |
| [Services](0012-service-runtime.md) | Tokio current-thread runtime and calloop wakeups |

## Device acceptance

Keep a separate record of the installed binary and kernel. Run the
[output checklist](0008-output-transactions.md) with direct scanout,
a banner forcing composition and a return to direct scanout. Check
60/120 Hz, DQE, rotation, touch, Squeekboard, lock, display power and
seat reacquisition. Record idle commits separately from panel activity.
Compare touch-to-presentation percentiles, missed deadlines and the first
frame after idle using the same workload and display mode. A host test or
a successful cross-build does not establish physical display behavior.
