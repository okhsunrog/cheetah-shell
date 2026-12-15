# Compositor rework and acceptance

Baseline: `fdadc00`. The [single-process decision](0005-shell-boundaries.md)
stands. One compositor thread owns policy, seat, motion, scene and output.
The service runtime handles blocking work. A gesture never waits for a
client round trip. The same decisions run on native, nested and headless
outputs.

## Host work

Use the December 14 review as the scope. The tests protect invariants and
agreed behavior. Keep the undecided parts of gesture physics and appearance
easy to experiment with instead of freezing a complete reference UX.

- [x] **Wayland clients.** Assign capabilities on connection. Only designated
  private clients can create layers, lock the session or inject keyboard
  input. Support security-context-v1 with no nesting. Test real registries
  and listener lifetime.
- [x] **Session lock.** Confirm a protected frame only on completion.
  After locker loss stay protected, revoke input and allow a fresh trusted
  instance to recover. Keep the optional swipe cover independent.
- [x] **Protocol and seat.** Separate protocol adapters from topology,
  geometry and input delivery. Exercise mapping, transient dialogs, popup
  grabs, focus loss and one-shot activation with real clients. Honor
  exclusive zones on each edge and layer keyboard interactivity.
  Run a documented WLCS subset against the production Wayland server.
- [x] **Services.** Move interactive preference persistence, pin changes
  and application startup off the compositor thread. Preserve ordering,
  report failures and check shutdown. Keep UI objects on their owner thread.
- [x] **Gesture arbitration.** Model competing candidates, claims,
  cancellation and handoff for client Back, deferred taps, system
  navigation, card dismissal, sheets, paging and sliders. Test conflicts
  and cancellation in addition to the happy paths.
- [x] **Frame lifecycle.** Separate scene building from rendering. Audit
  which committed surfaces a frame uses. Check callbacks, presentation,
  input-only changes, lock frames and delayed or rejected output. Exercise
  hidden commits, viewport and subsurface changes and layout deadlines.
- [x] **Lost output events.** Keep both buffers if the driver retires a
  transaction without a usable event. Only restart after a successful CRTC
  fence and an empty event queue. Test late events and failed recovery.
- [x] **Reproduction and inspection.** Expose surface trees, hit regions,
  damage and timing evidence. Record and replay timed input in test mode,
  excluding text, keys and buffers. Support tuning gesture physics in a
  running test session. Keep test control out of the native session.
- [ ] **Acceptance.** Provide one host entry point for formatting, lint,
  both feature sets, isolated service tests and graphical checks. Verify
  the packaged ARM64 binaries, document measurable limits and repeat
  the architecture review against the resulting code.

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
