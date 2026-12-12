# How Settings scrolls on Cheetah

This review covers the Linux phone backend and Slint [493992de](https://github.com/slint-ui/slint/blob/493992dee393306d114c80d6ee4d17c9108b9957/internal/core/items/flickable.rs). Settings uses a Flickable with a VerticalLayout. The app drawer and Overview have separate gesture handling in the compositor.

## Finger down, drag, release

1. Preserve the time of each libinput sample across a batch. Slint [#13687] and [#13689] gave the tracker nanosecond time and a path for touch history. Our single Settings contact uses Slint's internal Touch event. Recheck that adapter when [#14740] changes the event clock.
2. Slint [resolves a drag against clickable children](https://github.com/slint-ui/slint/blob/493992dee393306d114c80d6ee4d17c9108b9957/internal/core/items/flickable.rs#L482-L490) with an 8 logical pixel threshold on Linux and a 100 ms delay before forwarding a pending press. This is a child interaction delay. Dragging can start before it expires. [#13542] subtracts the dead zone for touch, which avoids an initial step. [#12448], [#13121] and [#14136] cover touch panning and the tap path through nested controls.
3. On Linux the [tracker selection](https://github.com/slint-ui/slint/blob/493992dee393306d114c80d6ee4d17c9108b9957/internal/core/items/flickable.rs#L84-L90) picks the inexpensive [iOS estimator](https://github.com/slint-ui/slint/blob/493992dee393306d114c80d6ee4d17c9108b9957/internal/core/items/flickable/velocity_tracker/ios.rs#L18-L47). It weights the last three segment velocities by 60%, 35% and 5%, oldest first. A [pause over 40 ms](https://github.com/slint-ui/slint/blob/493992dee393306d114c80d6ee4d17c9108b9957/internal/core/items/flickable/velocity_tracker.rs#L49-L80) before release suppresses the fling. [#14516] addresses reverse flings in the least-squares estimator used on Android, Windows and Wasm.
4. [#13396] separates the estimator from the [release simulation](https://github.com/slint-ui/slint/blob/493992dee393306d114c80d6ee4d17c9108b9957/internal/core/items/flickable/animation.rs#L122-L189). Linux accepts a fling at 50 logical pixels/s and uses the [Android OverScroller spline](https://github.com/slint-ui/slint/blob/493992dee393306d114c80d6ee4d17c9108b9957/internal/core/animations/simulations/android/spline.rs#L7-L64) with [friction 0.015](https://github.com/slint-ui/slint/blob/493992dee393306d114c80d6ee4d17c9108b9957/internal/core/animations/simulations/android.rs#L22). It clamps at bounds and discards residual momentum on another flick. [#15151] preserves normal inertia with reduced motion.
5. The bounce and momentum settings in the PR description are proposed syntax. [set_physics](https://github.com/slint-ui/slint/blob/493992dee393306d114c80d6ee4d17c9108b9957/internal/core/items/flickable.rs#L357-L362) is for internal tests. [#11030] and [#11154] are previous iterations. [#13574] closed unmerged. [#12503] adds spring easing for property animations. Adding easing to content-y during a drag would make the list trail the finger.

## What to watch upstream

- [#12702] aligns Android animation frames with display vsync. Cheetah uses its own DRM page flip event loop. Check the gaps between actual presentations during inertia separately from frames with a touch timestamp.
- [#15215] covers a changing scroll extent during animation. Recheck this on a Wi-Fi rescan that removes rows. [#15245] addresses tall rounded clips in FemtoVG. Neither fixes re-rasterization caused by our own cache boundaries.
- [#13946] and [#14092] cover programmatic movement. [#12009] explores snapping, useful for pages. [#15056] concerns accessibility scrolling. [#14352] and [#15481] concern wheel handling.
- For a physics comparison, replay the same samples through both estimators with the same spline, varying the speed and the final pause. Keep drag displacement one-to-one after the threshold. Test edge feedback separately, since overscroll would also change the cached region and its clipping.

## Compositor work

Keep Slint responsible for layout, input and kinetic motion. During a pure scroll Smithay only changes the source rectangle between the pinned header and the navigation area. Allocate the same extra length to the Flickable viewport and to its content so the logical range stays constant. Keep the start of the page cached while it fits. On longer lists, re-center after crossing the cache boundary. Use the same inset for accessibility and fix the input coordinate system at contact start.

The target page height is 1320 logical pixels including fixed bars. Extra space is limited to 240–620 logical pixels and available headroom under 8192 physical pixels. For a 1440 × 2976 app at 3.5×, the extra height grows from 1232 to 1644 physical pixels. This costs about 6.8 MiB more RGBA storage for the 4320-wide atlas while Settings is open, excluding any auxiliary GPU buffers.

## Comparing velocity estimators

A standalone Rust harness compiled both tracker implementations from the locked Slint source and passed their estimates to the same unbounded Android spline. Each synthetic input started with 24 samples at +1000 logical px/s. Every sample lasted 8333 μs. The table shows signed **additional travel in logical pixels** after release. These numbers describe the algorithms, not recorded gestures on the panel.

| Last three segment speeds, logical px/s | Linux default | Android target's estimator |
| --- | ---: | ---: |
| 1000, 1000, 1000 | 194 | 194 |
| 800, 500, 200 | 95 | 15 |
| 1200, 1500, 1800 | 320 | 523 |
| 500, −250, −500 | +10 | −75 |
| 1000, 1000, 1800 | 208 | 413 |
| 1000, 1000, 1000 then a 45 ms pause | 0 | 0 |

A blanket switch to least squares would respond faster to braking and would also accentuate a single final spike. The [Slint patch](../patches/slint-flick-reversal.patch) keeps the existing weighting. It cancels just the axis on which the last two deltas contradict the blended velocity. One aberrant sample at lift leaves the normal weighting intact. The regression test failed before the change (+187.5 px/s) and passed with the patch. The isolated test harness ran 25 tests including both new cases. The Nix build applies the patch to Slint master.

## Frame pacing on the main Settings list

At 120 Hz, inject 240 uinput move samples at nominal 9.5 ms intervals with a smoothstep trajectory. Move from y=2510 to y=1080 and back three times in a single contact, then hold for 25 ms and release. Repeat with y=2250 to y=1960 for the short stroke. Use x=745 throughout. Compare intervals between touch-bearing KMS flip timestamps within that contact. These include the final hold and omit frames without input. Screen recording and Panthor profiling were disabled.

| Stroke | Cache | Touch-bearing flips | Median / p95 / max interval in ms | Full paints in trace |
| --- | --- | ---: | --- | ---: |
| 1430 px | 176 logical px each side | 211 | 8.33 / 33.27 / 58.37 | 13 |
| 1430 px | Expanded, previous drag guard | 233 | 8.33 / 16.79 / 50.08 | 2 |
| 1430 px | Expanded, aligned guard and subpixel comparison | 239 | 8.33 / 16.81 / 25.02 | 0 |
| 290 px | 176 logical px each side | 229 | 8.33 / 16.70 / 50.01 | 2 |
| 290 px | Expanded, aligned guard and subpixel comparison | 232 | 8.33 / 16.80 / 33.37 | 1 |

On a second run with six alternating 540 px flings (16 linear steps, 9 ms apart, immediate release), keep the virtual device present until the animation finishes. Removing it immediately interferes with the event loop. From the last input-bearing flip through the following inertia frames, p95 was 8.48 ms both before and after the threshold and subpixel changes. Gaps over 25.5 ms fell from eight to one. The worst remaining interval was 33.34 ms. These are individual runs. The short stroke did not materially improve at p95, and these timings do not measure sensor-to-photon latency.

## What the Pixel spends time on

The shell uses two shared EGL contexts. In [paint](../src/shell_ui.rs) it finishes outstanding compositor work before writing the atlas, submits Slint drawing and waits for completion before Smithay samples it. In the forced uncached run, median times across 90 atlas paints were 0.45 ms, 10.21 ms and 11.35 ms respectively. The middle interval includes any driver blocking. The final wait only measures work still outstanding. Neither measures pure GPU time.

For a separate GPU check, use Panthor profiling mask 3 briefly and restore the old mask. Read the change in `drm-engine-panthor` from the compositor's fdinfo, counting each DRM client ID once. On Pixel 7 Pro at 1440 × 3120 the same long gesture on the expanded cache build gave the following totals. The second mode set `CHEETAH_UNCACHED_SCROLL=1`. No screen capture was running.

| Mode | Atlas paints | Scene submissions | Accumulated GPU job time, ms |
| --- | ---: | ---: | ---: |
| Cache, run 1 | 1 | 234 | 797 |
| Cache, run 2 | 2 | 234 | 811 |
| Uncached, run 1 | 91 | 48 | 1120 |
| Uncached, run 2 | 92 | 47 | 1153 |

These are GPU job counters over a gesture. Multiple jobs can overlap.

## Deferred painting and separate Settings surface

Each event still updates Slint's input state. The shell accumulates invalidations until DRM can take a frame. One Slint window supplies two independent GL textures using a translated render target. Under normal scrolling only the visible list offset changes. At a cache miss the page texture can be regenerated independently of the bars and drawer. This still traverses a shared Slint tree. At scale 3.5 in portrait the old RGBA8 + stencil8 target used 4320 × 6272 × 5 bytes. The new targets use 3127 × 4628 × 5 plus 1440 × 4620 × 4 bytes, approximately 94 MiB instead of 129 MiB before driver padding. Closing Settings releases its color texture.

The compositor signals a fence after sampling and the Slint context waits before writing. Slint signals a second fence and the compositor waits before sampling. The producer flushes both times. On older contexts or with `CHEETAH_SYNC_FINISH=1`, both transfers use glFinish. With fences, wait_us only times enqueueing the wait. Use presentation timestamps for comparisons. See the [separate client benchmark](pixel-render-bench.md#continuous-settings-scroll-on-pixel-7-pro) for GLES and Vulkan.

[#11030]: https://github.com/slint-ui/slint/pull/11030
[#11154]: https://github.com/slint-ui/slint/pull/11154
[#12009]: https://github.com/slint-ui/slint/pull/12009
[#12448]: https://github.com/slint-ui/slint/pull/12448
[#12503]: https://github.com/slint-ui/slint/pull/12503
[#12702]: https://github.com/slint-ui/slint/pull/12702
[#13121]: https://github.com/slint-ui/slint/pull/13121
[#13396]: https://github.com/slint-ui/slint/pull/13396
[#13542]: https://github.com/slint-ui/slint/pull/13542
[#13574]: https://github.com/slint-ui/slint/pull/13574
[#13687]: https://github.com/slint-ui/slint/pull/13687
[#13689]: https://github.com/slint-ui/slint/pull/13689
[#13946]: https://github.com/slint-ui/slint/pull/13946
[#14092]: https://github.com/slint-ui/slint/pull/14092
[#14136]: https://github.com/slint-ui/slint/pull/14136
[#14352]: https://github.com/slint-ui/slint/pull/14352
[#14516]: https://github.com/slint-ui/slint/pull/14516
[#14740]: https://github.com/slint-ui/slint/pull/14740
[#15056]: https://github.com/slint-ui/slint/pull/15056
[#15151]: https://github.com/slint-ui/slint/pull/15151
[#15215]: https://github.com/slint-ui/slint/pull/15215
[#15245]: https://github.com/slint-ui/slint/pull/15245
[#15481]: https://github.com/slint-ui/slint/pull/15481

### Pixel regression checks

Build [replay-scroll.c](../scripts/replay-scroll.c) with a static AArch64
Linux compiler. The test needs uinput access and the main Settings list
at the top in portrait. Use scale 3.5, 120 Hz and CHEETAH_TRACE_FRAMES=1.
Capture screenshots only after the movement ends.

* `replay-scroll reverse` moves up 611 px, then down twice by 14 px.
  After the 28 px drag threshold the expected net displacement is 555 px.
  Comparing row positions in XR24 scanout yielded 711 and 711 px on
  ec48d63 and 554 and 554 px with the patch.
* `replay-scroll pan` repeats the 1430 px stroke above. With the new
  layout and normal caching there were 238 touch-bearing flips and
  zero repaints. Intervals were 8.33 / 16.81 / 25.13 ms. Latency from
  the most recent synthetic touch to KMS was 10.91 / 14.95 / 23.95 ms.
  This excludes the physical digitizer and panel response.
* A separate six-drag and six-fling replay measured 8.34 / 16.69 /
  16.86 ms during drag and 8.33 / 8.47 / 16.80 ms during inertia.
  Ordinary cached panning was already close to the display limit.

With CHEETAH_UNCACHED_SCROLL=1, use the same pan to force a Settings
raster at every update. The two runs in each mode produced these results.

| Handoff | Page paints / touch flips | Median / p95 interval, ms | Median touch to flip, ms |
| --- | ---: | ---: | ---: |
| GPU fence | 131 / 131 | 16.67 / 25.01 | 21.79 |
| GPU fence | 134 / 134 | 16.67 / 25.00 | 21.64 |
| glFinish | 92 / 92 | 25.00 / 33.33 | 30.39 |
| glFinish | 91 / 91 | 25.00 / 33.30 | 30.37 |

A full redraw still exceeds the 8.33 ms frame budget. Keep the list
cache and GPU fences on the Pixel. A cold Settings launch can also pay
a substantial one-time cost for allocation and text rendering.
