# Where system settings live

Quick settings stay in the compositor. Rotation lock changes how the next touch coordinate and frame transform are interpreted. Wi-Fi and sound already have asynchronous typed service adapters. The tiles can expose their state immediately on the same display surface, even while the foreground application is slow. Showing them allocates no new process, Wayland window or renderer.

A future full Settings screen can start as a lazily created Slint page in this process. It should have its own navigation and model, receive a Back action, and preserve the foreground application when dismissed. Its pages can share the palette, typography, spacing and motion from cheetah-look. The Material components used in km003c-rs provide a reference for touch targets, theme roles and pressed states. Status icons and the navigation handle still have to remain legible on the underlying application.

Adding a Settings page increases the shell's failure surface. Hardware queries, authentication and service calls must complete asynchronously so a slow service cannot hold a page flip. Services retain authority over privileged operations. A separate Wayland client earns its launch and graphics setup cost when a tool needs crash isolation, a genuinely independent lifetime, or substantial work outside the compositor. A file manager or media player can ship with the phone, share cheetah-look and continue running or close independently. These criteria allow individual settings tools to move into clients later.

Phase 1 ships quick settings. The per-app navigation policy is edited in the user's cheetah-shell/edge-to-edge configuration and is reloaded while applications are running. A future Settings page can edit that same policy through the existing model.

## Built-in applications in the overview

A system application can have task identity without a separate process.
The deck would keep a stable task ID and route operations to either an
xdg-toplevel or a built-in Slint page. Both would participate in
activation, live previews, task switching, Back and closing. The built-in
page would own its navigation history and focus, handle IME and accessibility,
and release its view when its task closes. Quick settings would stay
available over either kind of task. Launching from the shade or opening
a specific settings section works with either hosting model.

The [Pixel comparison](pixel-render-bench.md#settings-page-inside-the-shell-and-in-a-wayland-client)
measures a cached page and an independently rendered window. The visible
cold-start difference makes lazy built-in system tasks worth exploring.
A separate client provides independent restart and fault isolation if
a panel or its libraries crash. Long-running device operations belong
in asynchronous service adapters in either case. The prototype benchmarks
the two presentation paths. The current task deck still tracks Wayland
windows, and a full Settings task has not shipped.
