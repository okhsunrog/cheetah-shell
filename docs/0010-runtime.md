# Compositor runtime

[main.rs](../src/main.rs) parses options. [Compositor](../src/runtime.rs)
owns the session and coordinates one output on one thread. The two event
loops keep their distinct callback state types. The outer loop watches the
Wayland listener, display and protocol event loop file descriptors.

## One iteration

1. [Events](../src/runtime/events.rs) collects redraw reasons, calculates
   the next deadline and dispatches calloop. Apply completed flips before
   routing input. Power and session lock changes can revoke input before
   the next frame. Process shell actions, Wayland commits and transient topology, including
   pending buffer imports. [Session](../src/session.rs) delivers input to
   Slint, applies actions, updates launch state and handles service replies.
   A cached scroll offset can move without invalidating the UI textures.
2. [Output policy](../src/runtime/output.rs) updates display preferences
   and the native mode target. Refresh-only announcements use the current
   Wayland scale. A new frame compares the requested geometry against
   the advertised output, including after a busy period.
3. [Scheduling](0007-frame-scheduler.md) selects idle, callback-only or
   scene preparation. Callback-only work uses the displayed snapshot and
   never acquires an output buffer.
4. [Preparation](../src/runtime/frame.rs) arranges the output, checks
   [layout readiness](0009-layout-transactions.md) and builds a snapshot.
   A deferred layout returns without a target. The outer loop still flushes
   configure events. A [paint plan](../src/scene.rs) compiles the ordered
   layers, sprites, clips and effects. Its source rectangles select Slint
   tiles. If repainting Settings moves its cached scroll window, the same
   frame samples the new offset. Lock preparation skips the entire plan.
5. [Submission](../src/runtime/submit.rs) runs the common scheduler gate.
   An eligible native fullscreen client can use direct scanout. Otherwise
   [GLES composition](../src/render.rs) executes either the protected path
   or the desktop plan. The renderer imports the selected buffers and
   receives a read-only texture lookup. Only an
   accepted submission advances scheduling and arms lock confirmation.
   An unchanged scene may still service callbacks.
6. [Probes](../src/runtime/probes.rs) handle optional readback, test RPC
   and benchmark sampling after composition. Protected frames never enter
   the readback path.

Nested and headless outputs publish after successful submission. Native
submission waits for a matching completion before publishing the snapshot.
A client callback grants permission to draw again and does not establish
presentation. KMS buffer lifetime stays with the [output transaction](0008-output-transactions.md).
