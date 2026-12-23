# Vulkan composition

The phone composes its frames with Vulkan, and Slint paints the interface with Skia on
the same device. `CHEETAH_RENDERER=gles` brings back GLES with FemtoVG, which also
steps in when the driver lacks something. Without either reason no GLES context exists.
The first part compares the two on the phone. The rest is the research before
it: what drawing costs on this GPU and what other compositors do.

## The two renderers in the shell

Pixel 7 Pro, 22 December 2026, both with compressed scanout and with the GLES
fixes below. A held finger moves the Overview card at 120 Hz.

| | GLES | Vulkan |
| --- | ---: | ---: |
| CPU of the shell, ms per frame | 2.8 | 1.4 |
| CPU of the shell while Chromium scrolls, s in one test | 2.85 | 1.46 |
| GPU, timestamps at 848 MHz, ms per frame | 0.31–0.36 | 0.48 |
| Touch to screen, median and p95, ms | 10.4 / 12.5 | 10.2 / 12.4 |
| Memory, GPU, little CPUs and `VDD_INT`, mW | 518 | 467 |
| The same with two clients redrawing in shared memory, mW | 533 | 512 |

The power without clients is one run for Vulkan and two for GLES. The last row was
measured later, with the `gpu_load` governor and with window pictures that stay
mapped. Of 873 frames 872 were on time with Vulkan and 868 with GLES.

Vulkan halves the CPU time. It does not shorten the touch latency, because both
renderers finish long before the display takes the frame.

That row used to be 647 mW with Vulkan, for two reasons. Panthor's governor asked
for the highest GPU clock once the GPU was busy for more than 45 % of the time, and
the memory clock followed. And window pictures were copied on their way to the GPU.
Copying through the GPU costs GPU time, and the host image copy of
Mesa maps and unmaps the picture each time. Now a picture is linear, stays mapped,
and the CPU writes the damaged rows into it.

The kernel's `drm-engine-panthor` counter adds up the driver's three queues, so it
shows twice the real GPU time for Vulkan. Timestamps slow Vulkan down, because
they make the queues wait for each other. Measure power without them.

While GLES still painted the interface, a test mode drew every Nth frame with GLES as
well and compared the pixels (`CHEETAH_COMPARE`, up to commit 9d546cf). Windows from
shared memory, GPU windows and Chromium, the drawer, the shade, Overview, four
orientations and frames after deep sleep have no pixel that differs by more than 2 of
255. The navigation handle is the exception, on purpose:
Vulkan shades each pixel of it by what is under that pixel. The lock screen, with
`swaylock`, has no pixel that differs at all.

The comparison found three faults of the GLES path, now fixed:

- Smithay's shader had 16-bit texture coordinates. The interface was drawn up to
  0.15 pixels off and lost a fifth of its vertical sharpness.
- The blurred backdrop repeated at its edges.
- Scaled windows mixed the opposite edge into their rim.

`CHEETAH_SHOT=FILE` keeps a picture of the screen in FILE, for debugging.

## The interface

Slint paints the bars, the drawer, the shade and Settings into textures when their
content changes. Skia records its own Vulkan commands and takes only the device and the
images from wgpu, so its pictures need no copy and no fence. 23 December 2026, GPU at
848 MHz, memory at 2028 MHz, the median of 30 repaints:

| Repaint of a whole texture, CPU and GPU, ms | FemtoVG, GLES | Skia, Vulkan |
| --- | ---: | ---: |
| Status | 0.5 | 0.6 |
| Home screen parts | 2.9–3.0 | 1.9–2.1 |
| Drawer | 3.7 | 1.9–2.0 |
| Shade | 2.3–2.5 | 1.1 |
| Shade for the first time | 41–42 | 13–16 |
| Drawer for the first time | 14–15 | 8–9 |

Vulkan composes in both columns. The other costs:

| | FemtoVG, GLES | Skia, Vulkan |
| --- | ---: | ---: |
| Proportional memory of the process, MB | 131–137 | 111–118 |
| GPU memory, MB (may count shared textures twice with GLES) | 263–285 | 156–159 |
| Overview gesture, mW | 473, 494 | 474, 476 |
| Program, MB | 44 | 57 |

The gesture costs the same, because the compositor only moves textures then. The text
looks the same, and the edges of circles are smoother.

These times are from before [partial paints](0011-slint-textures.md#partial-paints).

FemtoVG on wgpu was not tried in the shell. It was slower than FemtoVG on GLES in the
[drawer test](pixel-render-bench.md#slint-app-drawer).

Skia comes as a prebuilt library from rust-skia. `flake.nix` names the archive with the
hash of its version, so a new `skia-safe` needs new entries there.

## Video

Clients can hand over NV12 and P010 buffers, uncompressed. The two planes are two
textures and `video.frag` turns them into RGB. A client does not say which matrix
its video uses, so the shell guesses as players do: BT.709 from 720p on, BT.601
below. Mesa's GLES takes BT.601 for everything.

Colour bars from hardware decoders, shown by mpv with `--vo=dmabuf-wayland`, largest
error of the 75 % bars out of 255:

| | GLES | Vulkan |
| --- | ---: | ---: |
| 480p, 8 bits | 2 | 2 |
| 1080p, 8 bits | 32 | 2 |
| 1080p, 10 bits | 32 | 1 |

A 1080p video at 60 frames per second takes 334–338 mW with Vulkan and 331–348 with
GLES (memory, GPU, CPU and `VDD_INT`). High dynamic range is not mapped to the
screen's range. `wp_color_representation_v1` would replace the guess.

## Glass

The shade, the drawer and banners are frosted glass over what is behind them. The scene
below a pane is drawn a second time into a picture an eighth of the screen's size. That
is halved twice and doubled again with the dual filter of Bjørge, "Bandwidth-efficient
rendering", made for Mali. The last small pass also adds the tint and holds bright
pictures back, so that light text stays readable. The screen's own pass is not
interrupted: it draws one more textured quad, and blended bands for rounded corners.

Each pane has a picture of its own, so glass can lie on glass. The blur runs again only
when something behind the pane changes: a client commits, the shell repaints or a quad
below moves. While a finger pulls the shade over a resting page it runs once. The drawer
shows the wallpaper but not the cards, which move in every gesture. Windows under a
shade that is fully open are no longer drawn, and the glass keeps its last picture. GLES
has no blur and paints the plain tint.

A finger pulls the shade over Chromium at 120 Hz, 729 refreshes, 23 December 2026:

| | Opaque shade | Glass |
| --- | ---: | ---: |
| GPU at 848 MHz, median, ms per frame | 0.40 | 0.55 |
| Memory, GPU, CPU and `VDD_INT`, mW | 457–473 | 518 |
| Frames | 721–722 | 722 |

The drawer costs the same as before, 435–437 mW while a finger pulls it. The Overview
gesture takes 476–479 mW instead of 437–441, for the shelf.

A first version began at a quarter of the size, blurred every frame and tinted on the
screen. It took 0.92 ms and 595–609 mW.

## Compressed scanout

The display controller reads AFBC buffers since `gs-decon` learned it. It helps
both renderers. The picture is the same to the bit, checked with the display's own
checksums ([bench/vulkan](../bench/vulkan), `scanout check`).

| 120 new frames per second | Linear | AFBC |
| --- | ---: | ---: |
| GPU for a simple frame at 572 MHz, ms | 1.04 | 0.56 |
| Shell in Overview at 848 MHz, ms | 0.96 | 0.36 |
| Memory rails, mW | 348 | 235 |

DPP0 takes 16x16 sparse blocks without the YTR transform. Ten-bit buffers stay
linear.

# Research

Measured before that work: Mali-G710 MC7, Mesa 26.3.2, kernel 7.4. The GPU was
held at 572 MHz, its ceiling at the time, and the memory at 2028 MHz.
[bench/vulkan](../bench/vulkan) draws one 1440 × 3120 frame per case. GPU time
comes from timestamps. Four rounds agreed within 0.02 ms.

## The shell before

A finger held on the screen moved the card up and down for 2.4 s, 119 frames
per second. `/proc/PID/fdinfo` gave the GPU time of the process.

| Per frame | ms |
| --- | ---: |
| GPU | 1.92 |
| CPU, whole process | 5.2–5.9 |

`Composition::draw` is 87 % of that CPU time. 57 % of the process is one
function of Smithay, `TextureSync::update_read`. It creates a GL fence after
every texture it draws. The Mali driver submits all pending work for each fence,
and ignores Mesa's deferred flush flag. So every layer becomes a render pass of
its own: the GPU writes its tiles to memory and reads them back for the next
layer. In the benchmark the same picture costs 1.07 ms in one pass and 2.02 ms in
a pass per draw.

[smithay-texture-fence.patch](../patches/smithay-texture-fence.patch) creates
the fences once, when the frame ends. Smithay master has the same code.

| Per frame, clocks held | Before | After |
| --- | ---: | ---: |
| GPU, ms | 1.93 | 0.98 |
| CPU, ms | 5.3–6.1 | 2.9 |

With two client windows redrawing at 120 Hz and free clocks, two runs of each
version in the order old, new, new, old:

| Rails during the gesture, mW | Before | After |
| --- | ---: | ---: |
| Memory (`VDD_MIF`, `VDD2H_MEM`, `VDDQ_MEM`) | 560 | 390 |
| GPU | 176 | 107 |
| Little CPUs | 154 | 124 |
| `VDD_INT` | 90 | 60 |

The GPU stays at 151 MHz instead of 572, and no gesture fell under 119 frames per
second. The old version did in three of six.

## GLES and Vulkan on the same scene

Two scaled cards over a clear colour, one frame in flight, until the fence
wakes the caller. The scene of [bench/composition](../bench/composition).

| Renderer | Median, ms |
| --- | ---: |
| Smithay GLES | 1.58 |
| Smithay GLES, fences at the end of the frame | 1.22 |
| smithay-renderer-vulkan | 3.5 |
| bench/vulkan, plain shader | 1.0 |

Recording and submitting a whole Overview frame takes Vulkan about 0.3 ms of
CPU.

## Shaders

One program with every effect as a run-time branch is slow even when no effect
is on. The compiler must allocate registers for the longest path, and the GPU
evaluates the conditions for each pixel.

| Fragment program | Instructions | Registers | Full screen, ms |
| --- | ---: | ---: | ---: |
| smithay-renderer-vulkan's `quad.frag` | 777 | 26 | 3.65 |
| Our `layer.frag`, every branch | 208 | 13 | 2.80 |
| The same, specialised for nothing | 10 | 6 | 0.46 |
| Texture only | 6 | 6 | 0.45 |

A specialisation constant removes the unused branches when the pipeline is
built. That took 1.5–4 ms per variant here with a cold cache. The shell needs
about ten variants and can build them all at start.

`mediump` changed nothing for a plain texture: the compiler made the same code.

## A whole frame

Overview: wallpaper, two rounded cards, a transparent strip of text.

| How | GPU, ms |
| --- | ---: |
| `quad.frag` for everything | 6.38 |
| `layer.frag`, every branch | 4.90 |
| Specialised pipelines | 0.82 |
| … and only the rounded ends of a card use the rounding shader | 0.55 |
| … and the wallpaper is not drawn under the cards | 0.55 |

The last step gains nothing, because the GPU does it by itself. An opaque layer
drawn without blending cancels the pixels under it that have not been shaded
yet (forward pixel kill). Three full-screen layers cost 1.17 ms with blending
on and 0.45 ms with it off, as much as one layer. PanVK turns this off for any
draw that blends (`allow_forward_pixel_to_kill` in `panvk_vX_cmd_draw.c`). So the
opaque middle of a card must be a separate draw without blending. A depth
buffer adds nothing to that.

## Tiles

| Case | GPU, ms |
| --- | ---: |
| One full-screen layer | 0.45 |
| The navigation handle samples a copied row, as now | 0.94 |
| The handle reads the pixel below it from the tile (`VK_EXT_shader_tile_image`) | 0.46 |
| Compressed target (AFBC) | 0.45 |
| Uncompressed or linear target | 0.93 |

The copy ends the pass, so the whole frame goes to memory and back for a
540-pixel row. The tile read decides per pixel rather than by a vote over the
row, so the handle can change its shade along its length. `denial` keeps a
single colour by sampling the backdrop at most ten times a second and using the
result on a later frame.

The screen got a linear buffer then. The GPU writes 18 MB per frame, and 0.93 ms
does not improve with the GPU clock (0.97 ms at 302 MHz).

## Live blur

The finished frame, blurred at a quarter of the size with radius 8 (32 screen
pixels), then drawn over the whole screen.

| How | GPU, ms | Added |
| --- | ---: | ---: |
| No blur | 0.55 | |
| Three fragment passes | 1.86 | 1.31 |
| One compute dispatch in shared memory | 2.51 | 1.96 |

`denial` uses the compute form, which suits Adreno. Mali has no fast memory for
workgroups, and the compiler counts 35 cycles of loads and stores per thread.
Compute images cannot be AFBC either. Here fragment passes are better.

## What the referenced projects do

| Project | Licence | Worth taking | Not for us |
| --- | --- | --- | --- |
| [denial](https://github.com/denialwm/denial) `stagecraft` | GPL-3.0-or-later | Specialised pipelines built in the background with a list kept for the next start; opaque interiors split from edges; load operation chosen per pass; blur reused while nothing under it changed; handle colour sampled later | Compute blur; bindless tables; the size, 48,000 lines |
| [viewport-vulkan](https://github.com/codebam/viewport-vulkan) | MIT | A compact and readable Smithay `Renderer`: DMA-BUF import, foreign queue barriers, `sync_file` export | One shader converts colour for every layer; blending is always on; opaque regions are ignored |
| [smithay-renderer-vulkan](https://github.com/123llyrr/smithay-renderer-vulkan), taken out of [clarion](https://github.com/123llyrr/clarion) | MIT or Apache-2.0 | Tests of device loss and of imports | The universal shader; 26,000 lines |
| Smithay's Vulkan branch | MIT | Capability checks and memory import | Draws with compute into storage images, which cannot be AFBC on Mali |

Clarion publishes large gains over GLES. They are for Intel and NVIDIA, and the
GLES column names no compositor or scene, so they predict nothing here.

## Next steps

1. `wp_color_representation_v1` for video, and mapping of high dynamic range.

## Side finding

The driver skips writing tiles that did not change. A benchmark that repeats one
frame flatters uncompressed targets by half.
