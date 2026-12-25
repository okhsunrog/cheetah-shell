# Slint texture lifetime and repaint policy

The shell uses one Slint window, one renderer (Skia on the phone, FemtoVG
elsewhere) and one logical
[atlas](../src/shell_ui.rs). Physical storage is split into six
[texture slots](../src/shell_ui/tiles.rs). The existing input, accessibility
and scroll coordinates continue to use the logical atlas. Each draw
translates its source rectangle into local bottom-origin texture pixels.

## Native portrait example

These are nominal RGBA8 sizes for 1440 × 3120 at scale 3.5. They exclude
stencil storage, padding, driver allocations, cached layers, client images
and scanout buffers. In the 1080 × 2340 panel mode each dimension is 0.75
of these figures and each allocation about 56 % of them.

| Texture | Pixels | MiB | Contents |
| --- | ---: | ---: | --- |
| status | 679 × 336 | 0.87 | Clock, indicators and camera mask |
| sprites | 3127 × 1834 | 21.88 | Home, wallpaper, card controls and recovery labels, gauges, banners, Back, power and volume |
| drawer | 1440 × 2976 | 16.35 | Suggestions and application list |
| shade | 1440 × 2976 | 16.35 | Quick settings or the wake cover |
| settings | 1440 × 4620 | 25.38 | Settings including scroll overscan |
| notices | 1300 × up to 3147 | up to 15.61 | Cards of the shade's list, as many as there are |
| wallpaper | 1440 × 2976 | 16.35 | A picture of the user's behind Home and the cover, if there is one |

The status strip has a dedicated copy of the top-left region. A clock
change above a stationary app rasterizes 228,144 target pixels instead of
the former 14,471,756-pixel chrome texture. This is a ratio of target areas.
It does not predict speed, physical memory traffic or power savings.

After Home has appeared, status, sprites and drawer total 39.09 MiB.
Opening the shade brings this to 55.44 MiB. All five total 80.82 MiB,
and a long list of notifications 15.61 MiB more.
The previous chrome and Settings textures together used 80.58 MiB.
The first visit to a page can incur a texture allocation and a paint.

## Changes and visibility

The [paint plan](../src/scene.rs) identifies source rectangles before
painting. The raster cache uses the same lookup as the renderer for each
source, including the cached backdrop. Dirty textures stay pending until
a command uses them. Settings exports the header height and bottom inset
from Slint. Touch, accessibility and sampling share their pixel boundaries. A status change marks the strip and
shade. Time also affects Home. Battery changes affect Settings. Redrawing
card headers or memory gauges marks the sprites. Notification updates
include the status icon. General shell actions still invalidate several
slots conservatively. Closing Settings releases that texture. Other slots
normally remain cached until their physical dimensions change. Under
[memory pressure](0021-application-lifecycle.md#visibility-and-pressure),
the shell can also drop targets absent from the displayed plan once the
outstanding submission has finished. The first frame to use a dropped
target paints it again.

One pair of EGL handoffs covers all paints in a frame. The framebuffer
uses a shared stencil and detaches the final color attachment before
returning to Smithay. The [FemtoVG patch](../patches/slint-femtovg-framebuffer.patch)
clips unrotated translated draws to the target viewport so offscreen
items can be culled. Slint still maintains one live widget tree.

For a stationary application, [buffer repair](../src/render/damage.rs) tracks how
many consecutive submitted frames contain the current status revision.
A reused buffer older than that history needs the strip refreshed in
addition to ordinary client damage. A geometry change, invalidation or
unknown buffer age allows a full redraw. The nested host reports unknown
age. The standalone headless target preserves its single texture at age
one from submission until resize. [Frame diagnostics](0018-frame-inspection.md)
check partial repair on that texture.

## Partial paints

Skia repaints only what has changed. Slint keeps one record of changes for the
window, and each paint uses it up, also for parts that belong to other
textures. So [every texture has an age](../src/vulkan/skia.rs), the number of
paints since its own, as buffers of a swapchain do. Slint remembers the
changes of three paints. An older texture is painted whole.

A touch marks Settings for a paint even if nothing in it reacts, as when a
finger pulls a list that is at its end. Slint calls `request_redraw` once
something that the last paint has read changes. Without that call after a
paint of Settings, the texture is still right and stays.

The shell paints the shade and Settings once at start and throws the pictures
away. That loads glyphs, which takes longer than a frame has time for.

Two patches make Skia's paints cheaper on the phone.
[One](../patches/slint-skia-panvk.patch) turns off Skia's workarounds for Mali,
which are for ARM's driver and for Android 9. They gave every render pass its own
command buffer, for which PanVK allocates 256 KiB.
[The other](../patches/slint-skia-colorize.patch) colours icons as they are
drawn. Slint made a render pass for each.

23 December 2026, ordinary clocks, three runs each:

| | Before | After |
| --- | ---: | ---: |
| First opening of Settings, CPU, ms | 106–123 | 29–33 |
| Paints of Settings in six flings, three of them past its end | ~40 | 10 |
| One paint while a finger pulls at the end, ms | ~7 | none or 3 |

With all CPUs at their top clocks the first opening took 31 ms before. The clocks
rise too slowly for work this short.

## Inspect and test

Start `nix develop -c just test-mode` and use the CLI from another terminal.

```sh
target/debug/cheetahctl inspect textures
target/debug/cheetahctl status 09:41 52
target/debug/cheetahctl status 09:42 52
target/debug/cheetahctl inspect textures
target/debug/cheetahctl status system
target/debug/cheetahctl pressure memory
target/debug/cheetahctl inspect lifecycle
```

The test socket can override time and battery percentage for the shell
status model only. The system clock and charging policy are untouched.
Each slot reports its width, height, nominal allocated bytes, residency,
dirty state and cumulative paint count. A missing texture is dirty until
first use. `CHEETAH_TRACE_FRAMES=1` logs painted targets and the total area
of the batch.

Run `scripts/check-control ARTIFACT_DIRECTORY` for the status change,
deferred shade paint and Settings release. Use `scripts/check-pointer`
for interaction, translation and scrolling, and add `system` as its
second argument for the cover and notifications.

## Whole-output clears on nested GLES

On the Intel Arc MTL development host, a fresh Settings session occasionally
showed clear-color triangles through the clock, header and list. The edges
matched the diagonal of the full-screen clear quad and the diagonals of
later subrectangles. The status and Settings textures are separate. A
full repaint now clears the bound target directly with `glClear` under
Smithay's full-output scissor. Partial damage and the drawer's preserved
area still use clipped rectangles. This adds no blocking GPU wait.

Use `CHEETAH_CHECK_RESTARTS=12 scripts/check-pointer "$TMPDIR/restarts"`
to repeat the final language restore in fresh compositor processes.
The check compares each settled heading with the live translated version
in the first session. This tests the symptom on that rendering path and
does not identify a specific driver fault.
