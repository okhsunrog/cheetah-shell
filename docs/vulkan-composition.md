# Vulkan composition: what it can give this phone

Measured on 22 December 2026 on a Pixel 7 Pro: Mali-G710 MC7, Mesa 26.3.2,
kernel 7.4. The GPU was held at 572 MHz and the memory at 2028 MHz. 572 MHz is
the highest clock the GPU gets here, see [below](#side-findings).
[bench/vulkan](../bench/vulkan) draws one 1440 × 3120 frame per case. GPU time
comes from timestamps. Four rounds agreed within 0.02 ms.

## The shell today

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

The screen gets a linear buffer today. The GPU then writes 18 MB per frame, and
0.93 ms does not improve with the GPU clock (0.97 ms at 302 MHz). The display
controller can read AFBC in Google's driver. `gs-decon` in our kernel does not
support it.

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

## Moving the shell

Slint can already draw into a Vulkan image of ours: `FemtoVGWGPURenderer` and
`SkiaWGPU31Renderer` both have `render_to_texture`, and wgpu accepts an external
`VkDevice`. FemtoVG on wgpu was slower than on GLES in the
[drawer test](pixel-render-bench.md#slint-app-drawer) (98 against 120 frames
per second), Skia reached 120 on both.

1. A Vulkan `Composition` beside the GLES one, chosen at start. It takes the same
   paint plan. Slint stays on GLES and shares its textures as DMA-BUFs.
2. The same scenes on both, compared by pixels, GPU, CPU and energy.
3. Slint on Vulkan, one device, no EGL.
4. Effects that GLES cannot do cheaply: live blur, the tile-read handle.
5. AFBC scanout in `gs-decon`. It helps both renderers.

Continue after step 2 only if Vulkan beats the patched GLES path.

## Side findings

- `gs201_gpu_max_khz=572000` caps the GPU in the module options taken from
  Omamobile. devfreq still offers 848 MHz.
- The driver skips writing tiles that did not change. A benchmark that repeats one
  frame flatters uncompressed targets by half.
