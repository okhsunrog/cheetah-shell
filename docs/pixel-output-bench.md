# Pixel 7 Pro output measurements

Measured 2026-12-13 on one S6E3HC4, NixOS generation 69, Linux 7.3.8-cheetah, gs-decon with frames=2, screen_off=2 and dqe=3. The panel ran at 1440 × 3120 and DBV 921, with automatic refresh, no sunlight boost and no Night Light. All measurements used temporary binaries. No kernel changes were installed.

## First observation and recovery

The user reported crushed shadows after pressing Power to switch the screen off and back on. The running shell used GbmBufferedSurface and the previous DQE path. Its log shows a 2.102 s interval between the off and on messages. Display refresh was 60 Hz before blank, 120 Hz after wake and 60 Hz after settling. The first optical sample came after that transition.

A fullscreen Wayland client showed a static grid with 26 grey patches, chromatic patches and a #235C72 patch. A Pixel 8 Pro webcam sampled the glass from a fixed position. For each burst we measured the centers of the patches in five consecutive images. With Y computed from the camera RGB codes using weights 0.213, 0.715 and 0.072, the statistic was (Y40 − Y0) / (Y96 − Y0). The subscripts are input grey codes. The webcam reported manual exposure after selection. The surroundings also changed in the images, so white balance and exposure stability cannot be assumed. The ratios distinguish these two appearances in this setup. They do not measure luminance or panel gamma.

| Condition | Ratio | DCS 0F |
| --- | ---: | --- |
| Initial dark state, Natural | 0.288 | 80 |
| After ordinary soft sleep | 0.272 | c0 |
| After one full panel reset during blank | 0.549 | c0 |
| After five more soft sleeps | 0.527–0.539 | 80 and c0 |

The same shell process and test client stayed alive across recovery. The full linear XR24 framebuffer matched byte for byte before and after the reset. All 17,971,200 bytes had SHA-256 `8b50d60ad77095b6c5f9408dbcec32e0b78380c18abfedc7d2fcde92756c336b`. Both matrix properties were bypassed. Natural matched the DRM blobs at 65 input, 65 output and 4913 CGC nodes. The complete modetest plane and CRTC dumps matched. After the ordinary wake and after the reset, all 19 exposed panel fields matched too. DRM readback cannot establish the contents of the physical CGC banks. The reset is a recovery procedure. These measurements do not identify the original trigger.

## Search for a repeatable trigger

After recovery, 47 monitored soft wakes kept the normal appearance. The count excludes service restarts, the reboot, the hard reset itself, the earlier soft wake while already dark, and two independent backlight tests.

| Conditions | Wakes |
|---|---:|
| Installed shell, initial timing variations | 5 |
| Direct KMS, all color properties cleared | 14 |
| Direct KMS, Natural applied | 1 |
| New shell, composition and direct scanout | 2 |
| Installed shell, two close timing replays and a 19-cycle sweep | 21 |
| First Power cycle after rebooting into generation 69 | 1 |
| Installed shell, DBV 1187, 30 and 0 during sleep, restored to 921 before measuring | 3 |

The two close replays started at 60 Hz with vblank off. Their off-to-on message intervals were 2.101 s and 2.102 s. The sweep varied sleep time from 130 to 5040 ms and the delay before Power up to 22 s. It yielded ratios of 0.506–0.541. Neither a pixel-off command via brightness zero nor a backlight blank without panel sleep reproduced the effect.

After reboot, the inherited-state reset ran at 10.416 s. A test client replayed 5285 buffer updates with the previous boot's sequence of 60/120 Hz intervals. A missing pidof in the temporary unit prevented the scheduled Power press. The first actual blank occurred at 374.689 s instead of 354.089 s, after two extra refresh transitions. The off-to-on interval was 2.103 s. With the same pattern the ratio was 0.506 before the workload and 0.507 after wake. The post-wake panel snapshot matched the original dark snapshot including 0F = 80. The logged VDDI, VDDD and VCI supplies were dummy regulators, so the one-shot recovery demonstrates a panel reset without establishing a physical rail power cycle.

The transition into the dark state is still unexplained. A useful next capture would sample the panel around sleep exit, the first black frame, display on and the first DBV write. Stable registers after the transition alone do not distinguish the two states.

## Atomic output backend

The cross build of `669dfcf` ran as a temporary logind session with its own preferences. The deployed binary hash matched the local ARM64 build. We used the same pattern first via wl_shm and then via a native-size opaque XR24 DMA-BUF with an explicit linear modifier and viewport. The latter completed with zero_copy=true, including after a cover transition. Each path retained its own identical pixel data across a power cycle. Natural was restored after wake. The trace showed a NONBLOCK enable carrying the framebuffer and Natural together, followed by a rate-only switch without client presentation feedback.

| Settled scene | Elapsed | Shell ioctls across all threads | DECON flips | Frame starts | Trigger arms |
| --- | ---: | ---: | ---: | ---: | ---: |
| GLES composition | 10.052 s | 0 | 0 | 0 | 0 |
| Direct scanout | 10.063 s | 0 | 0 | 0 | 0 |

Both samples had vblank off and the trigger masked at each endpoint. Tests used strace on the compositor and before/after driver counters. These intervals exclude visible UI changes and do not estimate power consumption.

## Independent KMS tests

With the compositor stopped, two XR24 buffers carried the same pixels. We sampled after each completed update. The test matched the CRTC and the request cookie on nonblocking flip events. Five soft sleep cycles at 60 Hz and five at 120 Hz with all five color properties cleared kept the ratio between 0.483 and 0.492. Four further 60 Hz cycles with 2100 ms between the disable return and the enable request yielded 0.467–0.477.

With Natural, replacing its cube with a copy whose red and blue output channels were exchanged changed the camera sample at #235C72 from approximately (1,157,248) to (188,164,160). Two buffer flips retained the swapped appearance. Reinstating Natural returned it to (1,157,250). Each actual color-only change incremented frame_start and flips by one. A redundant request for the same property IDs after wake delivered an event with neither counter advancing. This is one reason to keep property-only completions separate from client presentations.

## Independent matrix scaling issue

With an otherwise bypassed pipeline, the test set the diagonal of each matrix individually to 1.0 or 0.5 in the DRM S31.32 interface. Each measurement used the same FB. The error below is the mean absolute difference of 26 camera grey samples relative to the preceding bypass sample, in camera code values.

| Matrix | 1.0 | 0.5 |
| --- | ---: | ---: |
| CTM | 20.48 | 1.35 |
| GS_GAMMA_MATRIX | 19.97 | 1.48 |

The difference repeated with Natural active. Both matrices behaved closest to bypass at half the requested gain. The current driver encodes unity as 0x4000 for CTM and 0x1000 for GS_GAMMA_MATRIX. Test 0x2000 and 0x0800 as the respective unity codes in the driver before relying on adjusted profiles. The experiment does not establish signed limits or justify a second compensation in the shell. This finding cannot account for the original dark capture with both matrices disabled.

## Repeating the optical check

The original test used a temporary Wayland client. The same 432 × 936 SHM pattern is available via `frame-client --levels`. It requests fullscreen, stays static and issues no further frame requests. Build it with `cargo build --locked --example frame-client` and launch it on the compositor's Wayland socket. Keep the camera and lighting fixed. Capture separate bursts of the same stable scene before blanking and after wake. Record brightness, refresh, thermal state, the input framebuffer and DRM properties independently.

Use ImageMagick and uv on the host. For these landscape images of the portrait display, the panel crop after rotation was approximately 346 × 758 pixels at (60, 26). Adjust it to enclose only the active display in the new capture.

```sh
scripts/measure-panel --rotate -90 --crop 346x758+60+26 before/*.jpg
scripts/measure-panel --rotate -90 --crop 346x758+60+26 after/*.jpg
```

The script uses the middle third of each patch and takes the median over one burst. With these bounds it reported 0.273 for the dark soft-wake burst and 0.546 for the matching reset burst. A different crop can change the last digits. A screen capture alone measures the digital input and cannot detect a fault downstream of scanout. Check for reflections, clipping, camera motion and other content before interpreting a change. Do not compare ratios from different cameras or use a universal threshold.
