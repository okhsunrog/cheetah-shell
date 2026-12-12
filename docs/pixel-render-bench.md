# Pixel 7 Pro renderer measurements

Measured on cheetah on 2026-12-12 with a 1440 × 3120 DSI output running at 120 Hz, Mali-G710 MC7, Mesa 26.3.1, PanVK 1.4.363 and release binaries. Phosh was stopped. A temporary Phoc session owned the screen, using the GLES renderer, display controller card2 and GPU renderD128. The shell and UI tests used its Wayland socket. The offscreen test opened renderD128 directly. GPU clocks and thermals followed the device's ordinary policy.

## Smithay composition

The test clears a 1440 × 3120 RGBA8 target and draws two scaled resident RGBA8 textures on a repeating trajectory. Each backend receives the same Smithay frame operations. Timing starts before frame recording and ends after the completion fence, with one frame in flight. Initial uploads, 60 warm-up frames, the final pixel check and display presentation are outside the measured interval. Both renderers returned RGBA (64, 120, 21, 255) at the sampled position.

| Renderer | Median per run, ms | P95 per run, ms | Frames above 8.33 ms |
| --- | --- | --- | --- |
| Smithay GLES | 1.89 / 1.84 / 1.91 | 2.17 / 2.42 / 2.19 | 0 / 720 |
| smithay-renderer-vulkan | 3.43 / 3.42 / 3.48 | 4.29 / 4.29 / 4.25 | 0 / 720 |

Run order was GLES/Vulkan, Vulkan/GLES, GLES/Vulkan. GPU temperature readings at run boundaries ranged from 55 to 59 °C. These measurements exercise the adapter's synchronous path for textures supplied without Wayland buffer owners. KMS presentation, concurrent frames, zero-copy Slint interop and energy per frame need separate measurements.

A second experiment changed the Vulkan implementation on its own. The stock fragment shader supports rounded corners, glass, tint, fading and color processing. The diagnostic shader used only `out_color = texture(tex_sampler, in_uv)`, which suffices for the opaque untinted cards in this test. Each variant completed the same trajectory and returned the same center pixel.

| Vulkan variant | Median per run, ms | P95 per run, ms |
| --- | --- | --- |
| Stock | 3.74 / 3.51 / 3.74 | 5.61 / 4.49 / 5.86 |
| Fold first full-screen clear into the attachment load operation | 3.64 / 3.61 / 3.32 | 5.16 / 5.34 / 4.97 |
| Sample-only fragment shader, original clear path | 1.77 / 1.81 / 1.95 | 3.66 / 3.72 / 3.76 |

The shader substitution accounts for most of the median difference in this scene. The experiments did not isolate individual shader instructions. A compositor could select a compact pipeline for plain surfaces and keep the full pipeline for the cards that need effects. The measured substitute is only valid for the benchmark's draw parameters.

The standalone renderer is pinned to commit `23d1692`. One local patch uses the platform C character type for Vulkan extension names on aarch64. The other exposes the existing function that delivers asynchronous pipeline preparation results. The benchmark warms the RGBA target before taking samples.

## Slint app drawer

The example uses the shell's AppDrawer component, five suggested items and 24 tiles with initials. It moves the drawer up and down once every two seconds at full display resolution and logical scale 3.5. The same release binary selected all five modes. Each ran twice for 12 seconds, in forward and reverse order. The table gives the mean of nine one-second Slint frame counts per run after discarding the first two counts. These are rendered UI frames, capped by the 120 Hz window system.

| Slint renderer | First run, FPS | Reverse run, FPS |
| --- | ---: | ---: |
| FemtoVG, OpenGL ES | 119.9 | 120.0 |
| FemtoVG, WGPU / Vulkan | 97.8 | 98.3 |
| Vello, WGPU / Vulkan | 31.9 | 31.4 |
| Skia, OpenGL ES | 120.0 | 119.9 |
| Skia, Vulkan requested (Slint reports WGPU) | 120.0 | 120.0 |

The test rerenders the Slint widget as it moves. The interactive compositor normally moves an already rendered atlas in its scene, so this table describes the cost of a different operation. A result at 120 FPS only establishes that the renderer reached the presentation limit under this load.

## Interactive shell

The actual nested GLES shell also ran fullscreen with two animated SHM clients. It repeatedly scaled the live windows between fullscreen and overview. Measured over 240 submit intervals after 120 warm-up intervals, the median was 8.31 ms, P95 was 9.03 ms and P99 was 9.58 ms. These are host buffer submission intervals. Measuring physical touch-to-photon latency requires input and presentation timestamps.

## Reproduce

From the repository root, enter `nix develop`. On the phone, point WAYLAND_DISPLAY at the host compositor for the windowed tests. For the Vulkan tests select the hardware ICD using VK_DRIVER_FILES. Run the composition benchmark on a device with /dev/dri/renderD128.

```sh
cargo build --manifest-path bench/composition/Cargo.toml --release --locked
cargo run --manifest-path bench/composition/Cargo.toml --release --locked -- gles
cargo run --manifest-path bench/composition/Cargo.toml --release --locked -- vulkan

cargo build --release --locked --example drawer-bench --features bench-ui,bench-skia
for renderer in femtovg femtovg-wgpu vello skia-gl skia-vk; do
    SLINT_DEBUG_PERFORMANCE=refresh_lazy,console SLINT_SCALE_FACTOR=3.5 \
        cargo run --release --locked --example drawer-bench --features bench-ui,bench-skia -- "$renderer"
done

cargo build --release --locked --bin cheetah-shell --example frame-client
target_dir=$(cargo metadata --no-deps --format-version 1 | jq -r .target_directory)
"$target_dir/release/cheetah-shell" --bench -- "$target_dir/release/examples/frame-client" --pair
```

## Native KMS gesture latency

Pixel 7 Pro, DSI-1 at 1440×3120 and 120 Hz, Mesa 26.3.1 Panfrost,
GLES compositor, Slint FemtoVG, Phosh and Phoc stopped. Set
`CHEETAH_TRACE_FRAMES=1` for timestamped KMS flips. Five round trips
opened and closed the app drawer. A kernel uinput direct-touch device
sent twelve 12 ms movement steps for each swipe. The metric is elapsed
CLOCK_MONOTONIC time from the most recent libinput touch sample represented
in a submitted frame to its DRM page-flip timestamp. It excludes touch
controller sampling and OLED scanline/light response.

| Touch-bearing frames | Median | p95 | Maximum | Within two refresh periods |
| ---: | ---: | ---: | ---: | ---: |
| 115 | 16.892 ms | 26.152 ms | 28.219 ms | 56/115 |

This initial full-frame composition path misses the 16.67 ms target at p95.

A second run compared the original renderer and a drawer renderer that reuses
the scanout buffer by age, clips the wallpaper behind the sheet and marks
the opaque atlas regions for GLES. The phone build was paused in all three
measurements. Five open/close pairs were sent per run. KMS captures after
both detents showed the home wallpaper, icons, drawer and navigation handle.

| Same-device drawer comparison | Touch-bearing frames | Median | p95 | Maximum | Within 16.67 ms |
| --- | ---: | ---: | ---: | ---: | ---: |
| Full redraw | 119 | 15.066 ms | 24.999 ms | 28.451 ms | 72/119 |
| Buffer age and opaque regions | 130 | 9.682 ms | 15.989 ms | 22.215 ms | 124/130 |
| Same optimized binary, repeat | 130 | 9.664 ms | 13.932 ms | 16.966 ms | 129/130 |

Five further swipes lifted an application into recents with two animated
Wayland SHM windows (`frame-client --pair`). Each swipe started at the
bottom handle, moved 1190 physical pixels and held for 420 ms. A tap
reopened the active card between trials. Only flips carrying a touch
timestamp during the lift and hold were counted. The phone had no Rust
builds running.

| Gesture | Touch-bearing frames | Median | p95 | Maximum | Within 16.67 ms |
| --- | ---: | ---: | ---: | ---: | ---: |
| App to recents, two animated windows | 60 | 17.759 ms | 26.821 ms | 28.632 ms | 28/60 |

The drawer meets the two-refresh target at p95 in both optimized runs.
Lifting a live window misses it, including at the median.

## Screen-on idle power

On the same Pixel, the max77759 buck was switched to force-discharge for
both samples. The battery gauge then measured actual discharge while USB
remained connected. The charger was restored to auto and the shell to
Cheetah after the run. Both launchers showed their own home screen at
backlight setting 1023. Each measurement used 27 one-second samples after
a 12 s settling period. Power is the mean of instantaneous battery current
times voltage; ± denotes the sample standard deviation.

| Session | Mean ± SD |
| --- | ---: |
| Cheetah Shell, native GLES | 2.915 ± 0.225 W |
| Phosh + Phoc | 3.077 ± 0.182 W |

This is one short sequential run including the different launcher images
on an OLED panel. It cannot isolate compositor overhead from display load.

## Native fullscreen and input checks

On DSI-1 the fullscreen test client allocated a 1440×3120 XRGB8888 linear GBM buffer with two colour bands. The primary-plane page flip completed and the KMS capture contained RGB (233, 134, 56) at the top and (40, 81, 175) at the bottom. Pulling down quick settings switched to composition. Closing it restored both bands and a second direct page flip.

With the physical phone turned on its side, SensorProxy reported `left-up`. The rotated GNOME Console accepted `pwd` and Return from Squeekboard through native touch and printed its working directory. Firefox accepted text-input-v3 commits. The power key switched the CRTC active flag from 1 to 0 and back. Volume down/up changed the PipeWire sink from 0.82 to 0.77 and back. On the accessibility bus the All Apps button returned true to DoAction and opened the drawer. Stopping a connected swaylock left a black KMS frame.

The Pixel rebooted into NixOS generation 50. The booted and current system
paths matched. The enabled shell service acquired card2 at 1440×3120@120
with zero restarts. Phosh was inactive. Tapping the Console icon and typing
`pwd` on Squeekboard returned `/home/okhsunrog`.

A separate Firefox profile with three disposable tabs and close warnings
enabled exercised both answers to a close request. Flicking the card sent
`xdg_toplevel.close`. Firefox painted “Close 3 tabs?” inside its existing
window. The card returned to the overview with the question visible.
Tapping it reopened Firefox at full size. Cancel preserved all three tabs.
After a second flick, choosing Close tabs destroyed the original toplevel
and Firefox exited successfully. The extra tap to interact with a prompt
in the overview is a usability limitation.

## Settings page inside the shell and in a Wayland client

Pixel 7 Pro, generation 51, native GLES, fractional scale 3.5, 120 Hz.
The experiment used the same Slint `ShadePage` from `ui/pages.slint`.
The shell keeps this page in its GPU atlas. The release
[`settings-bench`](../examples/settings-bench.rs) example creates its own
Wayland window with Slint winit and FemtoVG/GLES. It uses sample status
values and changes the rotation button locally. The shell uses its usual
status providers. Both paths went through the normal touch handlers.
The Pixel used a fixed 90-degree orientation for the runs.

Five rounds each started on Home. A tap on the camera-side bar opened the
embedded page. A tap on the launcher shortcut started the client, then
a swipe Home and a second shortcut tap returned to the same client. Each
round ended with the test process exiting. The filesystem and graphics
caches stayed warm. The new-process trial includes process startup, scene
activation and window animation. The built-in trial includes the existing
sheet reveal. Its page and texture were already allocated.

A uinput direct touch device timestamped the release with CLOCK_MONOTONIC.
A probe polled two pixels on the current linear primary-plane framebuffer
about every 3 ms. Page visibility required both a page-background sample
and the rotation tile colour at their final screen coordinates. Upon
seeing those samples the probe tapped the tile for 22 ms, retrying after
80 ms when the colour had not changed. The response time ends when KMS
shows the opposite tile colour. It includes probe taps and retries and
bounds the time to interaction from above. Taps during the reveal may
interrupt the sheet's settling animation. These measurements exclude the
physical digitizer and OLED response.

| Route | Visible controls, median (range) | Observed toggle response from opening, median (range) | Successful toggle release to visible change, median |
| --- | ---: | ---: | ---: |
| Embedded cached page | 135.5 ms (129.7–136.7) | 387.5 ms (380.3–390.2) | 22.0 ms |
| New Wayland process | 540.5 ms (528.0–605.3) | 952.6 ms (885.4–988.4) | 25.3 ms |
| Return to mapped Wayland window | 191.9 ms (185.5–192.3) | 539.5 ms (530.8–638.0) | 15.6 ms |

The median difference between the summed PSS of the shell and the client
while mapped and the shell PSS after client exit was **52.8 MiB**. Sending
the client to the background retained its allocation during these samples.
PSS from `/proc/PID/smaps_rollup` apportions shared mappings. This metric
does not measure all GPU allocations. The embedded page's existing
allocation is part of the baseline. Lazy construction of a full Settings
application, network enumeration and account discovery were outside this
experiment.

## Continuous Settings scroll on Pixel 7 Pro

`examples/settings-scroll.rs` instantiates the shell's SettingsPage with
sample values. A 4 ms timer drives the same time-based 400 logical pixel
smoothstep out and back every two seconds for 12 seconds. The client
repaints the list without the shell's cached pan. Run the release build
on a clear workspace at fixed 120 Hz, with no screen recording.

```sh
export SLINT_DEBUG_PERFORMANCE=refresh_lazy,console SLINT_SCALE_FACTOR=3.5
export WGPU_BACKEND=vulkan
export VK_DRIVER_FILES=/run/opengl-driver/share/vulkan/icd.d/panfrost_icd.aarch64.json
for renderer in gles vulkan vulkan gles; do
    ./settings-scroll "$renderer"
done
for renderer in vulkan gles gles vulkan; do
    ./settings-scroll "$renderer" --windowed
done
```

Generation 58, client-reported frames/s averaged over seconds 3–11 of
each run. Both renderers use the same release binary built with
`--features bench-ui --example settings-scroll`.

| Client surface | FemtoVG GLES | FemtoVG WGPU Vulkan |
| --- | ---: | ---: |
| 1439 × 3119 fullscreen | 119.33 / 120.00 | 49.67 / 50.44 |
| 1439 × 2891 maximized | 119.56 / 120.00 | 56.44 / 54.56 |

All eight runs used the same GLES compositor. The comparison includes
WGPU, the driver and presentation through Wayland. It cannot isolate
Vulkan API overhead or predict native Vulkan composition. Keep GLES for
Settings on this stack. The [in-process benchmark](slint-scroll.md)
measures page flips separately. A separate Vulkan run sampled with
`sample-kms 1` showed the header stationary and the list moving. An
unprotected read of a changing framebuffer can splice two frames.
