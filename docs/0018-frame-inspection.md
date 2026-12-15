# Inspect a displayed frame

Run `just test-mode` inside the development shell. From another terminal in
the same environment, use the built `cheetahctl` binary. Only the standalone
test backend listens on the control socket. The nested `--playground` can
cycle the visual overlays with F9. The DRM backend accepts neither mode.

```sh
ctl="$(cargo metadata --no-deps --format-version 1 | jq -r .target_directory)/debug/cheetahctl"
"$ctl" pause
"$ctl" inspect scene
"$ctl" inspect surfaces
"$ctl" inspect hit 720 800
"$ctl" overlay hit
"$ctl" screenshot hit.png
"$ctl" overlay surfaces
"$ctl" screenshot windows.png
"$ctl" overlay damage
"$ctl" status 09:42 52
"$ctl" inspect damage
"$ctl" screenshot damage.png
"$ctl" overlay off
"$ctl" status system
"$ctl" resume
```

## Coordinates and lifetime

`inspect scene` describes shell geometry. `inspect surfaces` lists the
[trees in the displayed snapshot](../src/snapshot/inspect.rs) in front-to-back
order. It excludes unmapped clients and hidden tasks. It includes clipped
and occluded children in selected trees. For each node:

* `id` is unique for a wl_surface within the session. `object` is the client's
  protocol number, which can be reused. `parent` records subsurface, popup or
  transient parentage. `root` identifies the top-level task or layer root.
* `bounds` and `clip` use oriented output pixels. Rectangles are x, y, width
  and height. `logical` is relative to the tree origin, before applying
  `scale`. `source` is the sampled source in surface-local coordinates.
* `input` contains ordered add/subtract operations relative to the surface.
  Null allows the whole surface. An empty list accepts no points. `visible`
  is the [eligibility test](0006-frame-snapshots.md#surface-commits-and-visibility)
  for painting and callbacks, independent of the input region.
* `version` advances on commits. The displayed `frame` need not change
  when an input-only commit updates routing without changing pixels.

`inspect hit X Y` asks the [first-contact resolver](../src/input/target.rs)
about one physical pixel, subject to current revocations. A client or layer
candidate includes the surface ID and local logical coordinates. A deferred
tap at the navigation edge may turn into a shell gesture. The eventual
winner is available through `inspect gesture`. A modal grab may consume or
dismiss on a press. This query does not send input or bypass a grab.

## Visual overlays

* **hit** samples that resolver at cell centres. Cyan identifies client
  content, blue the shade or status edge, green a slider, purple the drawer
  or a layer, pink a card control and amber navigation. Dark red marks
  blocked input. Settings uses blue-grey with orange at its Back edges.
  Use an exact point query for thin targets. The map shows shell routing,
  not individual widgets within an application or a Slint page.
* **surfaces** outlines clipped placements. Muted red marks covered content.
* **damage** tints changes relative to the preceding scene red. With any
  overlay enabled the renderer repairs the whole frame to erase old markings.
  `inspect damage` reports that actual repair and, while an overlay is active,
  a separate age-one estimate in `changes`. Both are conservative rectangles,
  not a pixel comparison. Disabling an overlay also repaints once.

`inspect` and `screenshot` are observational. A screenshot reads the last
submitted headless texture and a worker compresses it. The animation clock
can be paused while client commits, service events and Slint timers still
advance. Compare frame numbers on a static client. `scripts/check-diagnostics
ARTIFACT_DIRECTORY` checks that readback leaves the frame ID alone, overlays
leave no residue and a clock-only update repairs just the status strip.
