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
  with a shared colour for each application or shell region. A changed
  input region needs a new frame only if it changes a visible overlay.
  Individual widgets inside a client or Slint page remain private.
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

## Timing

`cheetahctl inspect stats` reports cumulative counts. `inspect timeline`
returns those counts and the last 240 submissions and rejections. An
input-only update and a callback batch have separate counters. The same
iteration can perform both. Waiting for layout never counts as a submission.

- `start_us` is relative to the runtime's monotonic start. The wall-clock
  durations `prepare_us`, `render_us` and `submit_us` cover layout and Slint
  paints, composition and output submission respectively. They include
  time spent waiting. The headless backend waits for its texture, whereas
  KMS normally receives an input fence.
- `gpu_ns` measures only the main GLES pass, from clear to the last draw.
  It excludes Slint, client uploads and backdrop preparation and can overlap
  CPU work. [EXT_disjoint_timer_query](https://registry.khronos.org/OpenGL/extensions/EXT/EXT_disjoint_timer_query.txt)
  is optional. A bounded queue polls availability on later frames, discards
  disjoint or saturated intervals and introduces no extra timer or GPU wait.
  A missing value is unknown. A direct scanout has no GLES measurement.
  In a nested session the last outstanding query can still be pending at
  shutdown. The sample count shows this gap. The loss counter only counts
  explicitly dropped intervals.
- Native `completion` attaches to the exact accepted frame ID. Times use
  the same origin as `start_us`. `ready_us` comes from the input fence.
  `present_us` comes from the DRM event or dispatch time when `hw_clock`
  is false. `touch_to_present_us` is a duration. Nested and headless
  reports leave hardware completion empty.
- `repair_px` is the area of the damage rectangles, including overlay
  repair. It does not measure memory traffic. The refresh period is a
  reference for each row, not evidence that a display missed a vblank.

The normal compositor leaves this instrumentation off. In addition to
the test output, `CHEETAH_TRACE_FRAMES=1` enables numeric `cheetah-timing`
records on the nested or native backend. No test socket is required for
tracing. The scheduler continues to use the native fence and presentation
timestamps independently of the optional GL queries.

## Self-contained browser report

```sh
# While a test session is running
"$ctl" timeline frames.html
"$ctl" inspect timeline >frames.json
# After the session, with just the saved JSON or one trace log
"$ctl" timeline from-json.html --json frames.json
"$ctl" timeline from-log.html --log session.log
```

Open the file locally. Choose a frame or use the arrow keys to see its
phases, reasons, timestamps and area. In each row the upper bar stacks
wall time on the compositor thread. The lower bar measures only GPU duration
and starts at zero for comparison. Where present, a dot marks fence readiness
and a diamond marks DRM completion relative to the start of preparation.
The dashed line is that row's nominal period. The default scale spans two
median periods. Fit all expands the scale to include outliers. The filter
selects submissions exceeding a period on either lane and rejected requests.

The report has no runtime dependencies. The parser accepts ordered events
from a single session. It embeds only the known numeric and enum fields.
It excludes unrelated log lines and unknown JSON fields. Totals cover the
entire recording. Percentiles use the retained successful rows and include
startup and any diagnostic overlays. The language switch selects Russian
or English and the colour scheme follows the browser.
