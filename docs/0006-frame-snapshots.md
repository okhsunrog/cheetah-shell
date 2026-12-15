# Route input against the displayed scene

The [process boundary](0005-shell-boundaries.md) stays the same.

## Frame ownership

The shell owns the desired state. While a frame is in flight, a redraw request keeps the latest changes pending. Once the output is ready, [SceneSnapshot](../src/snapshot.rs) records the front-to-back order of client trees, including dialogs, popups, subsurfaces and layer surfaces. Each placement records the transform used to render the window, the clip and a copy of the input regions. The snapshot holds Wayland handles for identity. The backend retains ownership of scanout buffers.

[Presentation](../src/presentation.rs) holds at most one submitted snapshot and one displayed snapshot. A matching completion publishes the submitted snapshot. Invalidating the output drops its routing metadata and preserves the increasing frame number. This lets a delayed completion carrying an old frame number be ignored.

For example, the screen shows an app with a popup. The app dismisses it while the next frame is pending. A contact over the popup still hits its saved rectangle. If its role or surface has died, the target is rejected even when the client reuses the same wl_surface. The newly exposed button can receive a new contact once the replacement frame completes.

## Shell geometry

[ShellFrame](../src/layout.rs) is the shell portion of an ordinary snapshot.
It freezes the output and work area, visible task rectangles, header and menu
sprites, drawer and shade positions, Settings card, brightness, overlays and
launch animation parameters. The [plan](../src/scene.rs) derives texture
samples, stacking order and effect parameters from that frozen state.
[Composition](../src/render.rs) executes those commands. Its adapters handle
[client imports](../src/render/clients.rs), [buffer repair](../src/render/damage.rs)
and [shader resources](../src/render/effects.rs). It never advances an animation or consults mutable
navigation state while painting. A session lock snapshot has no shell frame.

The input router consults the last published snapshot when a contact begins.
The client and layer hit test uses the same surface trees and input regions
as the seat. A drag can catch a sheet at the position in its displayed frame.
Header taps keep the original atlas coordinate, task ID, slot and source
rectangle. Reusing the slot for another task invalidates the tap. A banner
that disappeared cannot transfer a tap to its replacement or the app behind it.
Accessibility projects shell controls using the published frame.

A change to the shell snapshot conservatively requests a new frame even if
the Wayland content is identical. The metadata-only shortcut remains available
for changes to Wayland input regions with unchanged shell geometry and pixels.

In test mode, `cheetahctl inspect scene` reports physical rectangles as
`[x, y, width, height]` in the oriented output. Use `pause` and `advance`
before comparing a scene with a screenshot. Bounds describe placement and
may extend outside the display during a transition.

## Seat and lock

The current session lock and logical focus can veto a target immediately. The displayed scene must also allow the action. Overview cards keep rendering with client input disabled. A shade can block both the app and upper layer surfaces. A touch sequence keeps its first recipient and coordinate transform across motion and additional fingers. Incompatible output geometry or loss of the recipient cancels the sequence.

The lock owner retains the pending protocol confirmation. Only completion of the specific submitted lock frame can release it. A lock frame can be fully black while the lock client prepares its surface.

## Surface commits and visibility

The [commit hook](../src/presentation.rs) moves presentation requests into
a Wayland cached state entry on each real surface commit, even if the request
list is empty. Applying a synchronized child as part of a parent commit
keeps its version. Superseding a commit discards its pending feedback.
The submitted batch belongs to the accepted frame until completion. A
rejected submission can retry and an import failure discards that surface's
request. Frame callbacks can still unblock the client.

[Visibility](../src/snapshot/visibility.rs) clips each tree against the
output and, for applications, its window. One opaque rectangle can prove
complete coverage. Within a tree the comparison uses logical coordinates.
Between trees it rounds coverage inwards and the tested extent outwards.
This can conservatively keep a partially covered surface active. Separate
input regions still allow a click through a transparent input hole.

## Scope of the guarantee

* Nested mode publishes on successful host submission, which estimates display time. The phone associates the frame number with the accepted [output transaction](0008-output-transactions.md) for composition or direct scanout. DRM events identify a CRTC. Correct attribution still requires the backend to retire the right buffer. A driver that emits the ordinary event on a failed latch needs a separate way to establish success before lock confirmation can be guaranteed.
* The snapshot describes placement. Rendering still imports the current buffers synchronously before dispatching further Wayland requests. Moving rendering to a different thread would also require immutable buffer versions and synchronization.
* Slint retains its live widget tree, including scrolling and text editing inside Settings. Gesture arbitration and keyboard focus can revoke access before presentation. [Frame scheduling](0007-frame-scheduler.md) uses the selected nodes for frame callbacks. The coverage test omits unions of smaller occluders, translucent effects and arbitrary opaque subregions. It cannot determine which pixels the panel actually displayed.

## Checks

Run `cargo test --locked --bin cheetah-shell` in the Nix development shell. [Snapshot tests](../src/snapshot/tests.rs) drive delayed completion and reset explicitly. The [feedback tests](../src/server/fixture/frames.rs) check real callback and presentation resources, synchronized children, viewport clipping and changing opacity with the same buffer. The [touch test](../src/touch_test.rs) creates a real Wayland connection on a local socket pair and checks cancellation after a frame with two contacts. The [Smithay patch](../patches/smithay-touch-cancel.patch) retains active contacts across frame delivery until up or cancellation.

Use `scripts/check-desktop` and `scripts/check-pointer` for nested rendering and interaction checks. These tests do not exercise physical page flips or the hardware session lock.

The host suite also runs the optional surfaceless EGL test in
[render.rs](../src/render.rs). It fills a 1440 × 3120 target with magenta,
checks the fill, then draws a sealed frame with no locker surface. It
requires opaque black in every pixel for all four rotations and fails
if the renderer asks for a shell texture. The normal desktop and protected
passes share the full-target clear. The structural scanout check vetoes
any visible lower layer, including a narrow gap after fractional scaling.
