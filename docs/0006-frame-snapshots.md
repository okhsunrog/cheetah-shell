# Route client input against the displayed scene

This is the first step of the compositor rewrite. The [process boundary](0005-shell-boundaries.md) stays the same.

## Frame ownership

The shell owns the desired state. While a frame is in flight, a redraw request keeps the latest changes pending. Once the output is ready, [SceneSnapshot](../src/snapshot.rs) records the front-to-back order of client trees, including dialogs, popups, subsurfaces and layer surfaces. Each placement records the transform used to render the window, the clip and a copy of the input regions. The snapshot holds Wayland handles for identity. The backend retains ownership of scanout buffers.

[Presentation](../src/presentation.rs) holds at most one submitted snapshot and one displayed snapshot. A matching completion publishes the submitted snapshot. Invalidating the output drops its routing metadata and preserves the increasing frame number. This lets a delayed completion carrying an old frame number be ignored.

For example, the screen shows an app with a popup. The app dismisses it while the next frame is pending. A contact over the popup still hits its saved rectangle. If the popup resource has died, the target is rejected. The newly exposed button can receive a new contact once the replacement frame completes.

## Seat and lock

The current session lock and logical focus can veto a target immediately. The displayed scene must also allow the action. Overview cards keep rendering with client input disabled. A shade can block both the app and upper layer surfaces. A touch sequence keeps its first recipient and coordinate transform across motion and additional fingers. Incompatible output geometry or loss of the recipient cancels the sequence.

The lock owner retains the pending protocol confirmation. Only completion of the specific submitted lock frame can release it. A lock frame can be fully black while the lock client prepares its surface.

## Scope of the guarantee

* Nested mode publishes on successful host submission, which estimates display time. The phone associates the frame number with the accepted [output transaction](0008-output-transactions.md) for composition or direct scanout. DRM events identify a CRTC. Correct attribution still requires the backend to retire the right buffer. A driver that emits the ordinary event on a failed latch needs a separate way to establish success before lock confirmation can be guaranteed.
* The snapshot describes placement. Rendering still imports the current buffers synchronously before dispatching further Wayland requests. Moving rendering to a different thread would also require immutable buffer versions and synchronization.
* Shell gestures, Slint controls and keyboard focus policy still live in their existing modules. [Frame scheduling](0007-frame-scheduler.md) uses the selected nodes for frame callbacks. Full occlusion tracking and commit-specific presentation accounting remain separate work.

## Checks

Run `cargo test --locked --bin cheetah-shell` in the Nix development shell. [Snapshot tests](../src/snapshot/tests.rs) drive delayed completion and reset explicitly. The [touch test](../src/touch_test.rs) creates a real Wayland connection on a local socket pair and checks cancellation after a frame with two contacts. The [Smithay patch](../patches/smithay-touch-cancel.patch) retains active contacts across frame delivery until up or cancellation.

Use `scripts/check-desktop` and `scripts/check-pointer` for nested rendering and interaction checks. These tests do not exercise physical page flips or the hardware session lock.
