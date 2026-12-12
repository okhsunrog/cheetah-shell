# Keep the compositor and built-in shell UI in one process

**Accepted on 2026-12-12.** Keep one modular Rust executable on desktop
and phone. Smithay and Slint share the process and GPU resources.
Use Rust modules or crates to separate responsibilities as the shell grows.

## Ownership and frame timing

* The compositor owns the Wayland session, input routing, focus, display
  geometry, lock enforcement, gesture progress and final composition.
* Overview stays entirely in process, including the carousel, live windows,
  icons, titles and dropdown menus. Slint paints the controls. Smithay
  places each window and its controls from the same frame's gesture state
  and maps input back to those controls. A swipe must never wait for an
  IPC reply or a fresh client buffer to advance the animation.
* Home, the drawer, status bar, shade and [Settings](0004-system-settings.md)
  use the embedded Slint UI. Settings remains a task with its own card.
  Existing layer-shell support stays available to Wayland clients.
* Keep blocking I/O off the frame loop. Use asynchronous service calls
  or workers. Isolate individual high-risk workloads such as media
  decoding in helper processes when warranted.

At 120 Hz a frame lasts 8.33 ms. Keeping one owner of motion avoids
coordinating two animation loops during a drag. A split could also reuse
cached textures, but would add buffer lifetime, input routing and restart
logic. We have no measurement showing that a split necessarily adds lag.

## Trade-off and reasons to revisit

A fatal UI fault can end the Wayland session and disconnect applications.
We accept that risk for now. Revisit the boundary if preserving clients
across a full UI restart becomes a requirement, or if repeated failures
or measured stalls persist after isolating the responsible subsystem.
The two-process design and experiment below are deferred alternatives.

## Failure scenarios

* For a responsive prototype, separate the rendering loop from blocking
  services, and keep the gesture path local.
* For a daily driver where restarting the whole UI must preserve external
  applications, put the Wayland server and the UI in different processes.
  The server must continue to service clients without a live UI.
* If only a particular subsystem needs containment, isolate it first.
  A browser engine, plugin host or media decoder has different resource
  and failure characteristics from a battery label.
* Surviving failure of the display server itself is a separate problem.
  Neither supervising it nor restarting it with the same socket name
  reconstructs the clients' Wayland objects.

## Current cost model

[ShellUi](../src/shell_ui.rs) owns a single Slint window adapter, FemtoVG
renderer, icon cache and framebuffer. Its EGL context shares GL objects
with Smithay's context in this process. [Scene](../src/scene.rs) places
regions of the resulting texture alongside live client surfaces.
When a sheet moves, the compositor can reuse its pixels and change the
crop or destination. When Slint actually paints, the implementation
calls `glFinish` before and after the write. Those waits belong in the
profile even in the single-process baseline.

The native upright [panel](../src/panel.rs) has a 1440 × 2976 work area
after the 144-pixel status region. At scale 3.5 the atlas has 1022 extra
rows. Its RGBA8 allocation is 2880 × 3998 × 4 bytes (43.9 MiB) or
4320 × 3998 × 4 bytes (65.9 MiB) with Settings. These are nominal colour
sizes, excluding stencil, alignment, compression, caches and scanout.
Three copies of the latter would be 197.7 MiB. A separate 1440 × 144
status strip is 0.79 MiB. Split surfaces by how often they change,
allocate full pages on demand, and retain only a bounded set of buffers.
This also avoids turning the maximum texture dimension into an app limit.

[Earlier Pixel results](pixel-render-bench.md#settings-page-inside-the-shell-and-in-a-wayland-client)
compare a pre-rendered page with launching and revisiting a separate app.
A resident UI process drawing another page was never measured there.

## Alternatives

| Deployment | Strength | Main failure or cost | When to choose |
| --- | --- | --- | --- |
| One process, explicit Rust modules | Direct calls, shared caches, simple tracing | A fatal UI error ends the session. A synchronous stall delays every client | Phase 1 and baseline |
| One process with an independent UI thread | Layout work may overlap composition | Thread affinity, buffer ownership and fences. Fatal errors still propagate | Profiling shows UI CPU work blocks frames |
| In-process shell with selected helper processes | Protects against faults in particular services and decoders | The Slint renderer remains in the display server | A small number of risky components dominate |
| Core plus one resident Slint UI | UI restart preserves external clients. Built-in pages share models and caches | Recovery protocol, separate GPU resources and synchronization | Full shell restart is a product requirement |
| Independent Wayland clients for panels and apps | Separate releases, independent restarts and toolkit choice | More connections, renderers, idle tasks and cross-client choreography | Independent apps with long-lived work or distinct permissions |
| External window manager in the style of river | Replaceable layout and management policy | Transactions, policy timeouts and fallback management | Supporting multiple window managers is a goal |

A process boundary isolates crashes. Access to sensitive services still
requires its own authorization policy. Modules can be independently
tested and built as crates under any deployment.

## Deferred alternative — two processes

Keep the display socket, client objects, DRM/KMS, seat, focus, touch
arbitration, display transforms, hardware cutout, scene, presentation
and session lock in the core. Keep a single owner of gesture progress.
The core knows each live task by a stable identifier. A title, app ID
or array index cannot identify one of several windows across restarts.

A resident UI owns Slint models, translations, icons, settings, launcher,
notification content, system service integration and menu layout.
Opening Settings can create a regular [xdg_toplevel](https://wayland.app/protocols/xdg-shell)
in that process. The compositor already handles its activation, close
request, text input and appearance in the deck. Other applications can
reuse the Material library without sharing its lifetime.

Use [layer-shell](https://wayland.app/protocols/wlr-layer-shell-unstable-v1)
for rectangular panels such as volume feedback and notification banners.
Use the background layer for static wallpaper if useful. Keep the system
bar's reserved space in the core during a UI restart. Avoid reserving
it again through exclusive zones. The existing [layer handling](../src/layers.rs)
only folds a bottom inset into client sizing. Check rotation, input regions
and stacking before moving a panel.

For interactive sheets and card labels, a small private Wayland extension
could identify a surface's role and task and attach metadata atomically
with the surface commit. Restrict it to the UI connection supplied by the
core. Accept actions against a live task and the current UI generation.
Reject expired IDs, invalid geometry and out-of-date rotation serials.
A surface gets one Wayland role. Use separate surfaces for different roles.

Keep the UI renderer and its caches in the UI process. Multiple stock
Slint windows can have distinct renderers. Sharing one renderer across
targets requires a deliberate adapter or a small shared atlas. Pass GPU
buffers via [linux-dmabuf](https://wayland.app/protocols/linux-dmabuf-v1)
when supported. Agree on formats and modifiers, respect readiness and
release synchronization, and reuse the last ready frame if the UI is late.
No synchronous IPC belongs between touch motion and KMS submission.

### Example trace

1. The UI provides a labelled chip for task 41 and the hit area in its
   local coordinates. The core retains it alongside the last ready sheet.
2. On each drag sample the core places the live application, its chip and
   the neighbouring cards using the current gesture transform. The client
   keeps receiving frame callbacks. It never has to export a screenshot.
3. On a tap the core inverse-transforms the coordinates into the chip.
   The UI opens its menu. An explicit close action requests normal
   `xdg_toplevel.close`. The client may show a confirmation or cancel.
4. On UI loss, cancel input grabs owned by that connection. Drop its
   surfaces and show the active client or a minimal fallback. During a
   lock, render black until a trusted lock surface is ready. Never
   transfer unlock authority to an arbitrary reconnecting client.
5. Restart with backoff and send a fresh output and task snapshot.
   Restore the selected Settings page where safe. Never persist Wi-Fi
   passwords or replay a pending connection request during recovery.

## How to evaluate a future split

First separate task identity, scene placement and shell actions in Rust.
A local implementation can exchange typed state without serialization.
Do not implement every operation twice. Keep one smaller experimental
path for a panel and a live card header until it proves useful.

On desktop, run the same animated Wayland client throughout. Stop the
UI for two seconds, resume it, then kill and restart it. Check the same
client connection and surface survive and its frame counter advances.
Repeat during a drag, rotation, a close dialog and lock. Check for input
leaks and stale task actions. Simulate a crash loop and unavailable GPU
buffer imports. Compare identical warm and cold scenes.

On device, when testing resumes, measure p50/p95/p99 touch-to-presentation,
missed vblanks, GPU waits, wakeups, idle power, PSS and buffer allocations.
At 120 Hz one refresh takes 8.33 ms. The existing two-refresh tracking
target is 16.67 ms. Report tail latency and dropped frames alongside
medians. Keep the single-process path if isolation brings little value
and the split adds a frame. If UI survival becomes mandatory, fix the
critical path before enabling the split.

[River's design](https://isaacfreund.com/blog/river-window-management/)
is useful for atomic state changes and avoiding round trips on steady
frames. [Dux](https://duxlabs.dev/docs/1.6/dankmaterialshell/overview)
illustrates process supervision and coherent UI across services. Neither
requires adopting another project's entire deployment model.
