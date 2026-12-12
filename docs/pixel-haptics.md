# Overview haptics on the Pixel 7 Pro

## Stock measurements, 2026-12-12

Cheetah ran CP4A.261205.008.B2, Android kernel 6.1.172, haptics driver
14.5.0 and DSP driver 4.1.1. I injected touch gestures into Settings at
1080 × 2340 and checked the final Nexus Launcher state. The times below
are software events from vibrator_manager and the vendor HAL. Measuring
actuator acceleration would require a separate sensor.

| Swipe from Settings | Launcher state | Manager ramp duration | HAL ramp play to stop | Subsequent effect |
| --- | --- | ---: | ---: | --- |
| 135 ms flick | Normal (Home) | 63 ms | 9 ms | none |
| Swipe and hold, run 1 | Overview | 61 ms | 11 ms | CLICK at 0.70 |
| Slower swipe and hold, run 2 | Overview | 181 ms | 119 ms | CLICK at 0.70 |

Each gesture starts a composition of 50 LOW_TICK primitives. Scale
increases from 0 to 1 in steps of 1/49 with no inserted pauses. At 12 ms
per primitive the full train would take 600 ms. All three runs cancelled
it early. The second request in Overview came from Android's system UID
(multisensory token 12). Filtering solely by launcher UID misses it.

Run 2 within second 10:12:36 in the HAL history on /dev/input/event5

| ms | Event |
| ---: | --- |
| 206 | compose LOW_TICK ramp |
| 229 | upload 404 bytes into open wavetable (OWT), play effect handle 14 |
| 348 | stop handle 14 |
| 375 | erase handle 14 |
| 452 | compose CLICK, scale 0.70 |
| 457 | upload 12 bytes and play handle 14 again |
| 470 | observed vibe_state 1 |
| 495 | observed vibe_state 0 |
| 506 | erase handle 14 |

The HAL reports global gain 100% in both compositions. Its last OWT
payload was `00 00 01 00 00 44 02 00 00 00 00 00`. The section level
0x44 is 68, consistent with round(0.70 × (95 − 5)) + 5. Index 2 selects
CLICK. Handle 14 is temporary. The 59 ms framework duration includes
setup and cleanup. Do not copy it into a 59 ms rumble.

### Reproduce

On an unlocked rooted Android phone, run these gestures separately.
Collect the snapshot after each using a fresh directory. The script
reads previous history too, so compare timestamps. Keep the directory
private since the HAL includes unit-specific factory calibration.

```sh
adb -s "$serial" shell 'am start -W -a android.settings.SETTINGS >/dev/null
sleep 0.8
input swipe 540 2334 540 1250 135'
sleep 1
scripts/inspect-pixel-haptics "$serial" "$dir/home"

adb -s "$serial" shell 'am start -W -a android.settings.SETTINGS >/dev/null
sleep 0.8
input touchscreen motionevent DOWN 540 2334
for y in 2310 2270 2200 2080 1970 1810 1700 1640 1600
do
    input touchscreen motionevent MOVE 540 "$y"
    sleep 0.025
done
sleep 0.6
input touchscreen motionevent UP 540 1600'
sleep 1
scripts/inspect-pixel-haptics "$serial" "$dir/overview"
```

## From the Pixel HAL to the motor

The [Google HAL reference](https://android.googlesource.com/platform/hardware/google/pixel/+/273097e5d6a42f03ab06e2af292bf6bcfaf698dd/vibrator/cs40l26/Vibrator.cpp)
uses EVIOCSFF, FF_PERIODIC and FF_CUSTOM. The simple physical effect
payload is a pair of 16-bit words identifying RAM bank and index.
Vibrator::compose packs level, index, repeats, flags and delay into OWT
sections. On the tested build even the single Overview click used OWT.
The following physical timings come from the production HAL dump.

| RAM index | Use | Drive, ms | Brake, ms |
| ---: | --- | ---: | ---: |
| 2 | CLICK primitive, also simple TICK, CLICK and HEAVY_CLICK at different levels in the reference | 9 | 17 |
| 9 | LIGHT_TICK, TEXTURE_TICK | 5 | 0 |
| 10 | LOW_TICK | 12 | 0 |

The [Google kernel reference](https://android.googlesource.com/kernel/google-modules/amplifiers/+/aba0cca145df5e55d1c5c4294a90bc382b0d2ec1/cs40l26/cs40l26.c)
checks NUM_OF_WAVES, forms the RAM trigger as 0x01000000 + index,
programs TIMEOUT_MS and SOURCE_INVERT and handles gain through the
SOURCE_ATTENUATION Q21.2 table. Compose also needs OWT allocation,
completion, cancellation and release. These public references describe
the mechanism. The installed binaries may differ.

## What Cheetah can reuse

All five vendor files matched the SHA-256 sums in the local CP4A
firmware tree under usr/lib/firmware/updates. Linux 7.3.8-cheetah loads
cs40l26.wmfw (7.2.91) and cs40l26.bin (2025-03-11). The extra files are
the calibration firmware and SVC/DVL tuning. Their presence does not
prove they are applied. Stock reports 14 physical waves. On this unit
F0 is 146.83 Hz and Redc 12.62 ohms versus board defaults of 145 Hz and
13 ohms. Stock showed F0 compensation enabled, Redc compensation disabled
and q_stored zero even though a factory Q value exists.

The local drivers/input/misc/cs40l26-vibra.c programs BUZZ_EFFECTS2
(mailbox 0x01800081). The Linux memoryless FF layer times the stop.
[Shell feedback](../src/haptics.rs) requests FF_RUMBLE for 7 ms at 0x3300
once [Lift](../src/gesture.rs) recognizes a 110 ms hold. It has no
cancellable lift texture or shaped click. The gesture is independent of
keyboard feedback.

1. Keep the current fallback for generic clients. Validate the DSP version,
   table size, control locations, protection settings and per-device
   calibration at probe. Handle amplifier faults and completion before
   enabling new effects. Avoid embedding this phone's calibration.
2. Support bounded, named RAM effects with gain, cancellation and reset
   handling. Start with index 2 and measure completion against 26 ms.
   Keep the driver's arbitration shared with ordinary rumble. A real
   FF_CUSTOM upload path requires moving beyond ff-memless and the
   current high-level evdev wrapper. Never infer a click from duration.
3. Add a validated OWT recipe for the ramp and click. Keep sections on
   the DSP and uploads off the frame loop. A cached recipe can avoid the
   observed 22–23 ms ramp upload delay if ownership survives suspend.
   Invalidate handles on DSP reset. Reject unsupported tables.
4. Trigger the ramp once on upward lift recognition, cancel on reversal,
   release, lock or loss of the gesture, and confirm Overview once on
   hold while the finger is down. Check quick Home, held Overview,
   aborted lifts and interruption by another FF client. Compare software
   timings and physical feel separately before enabling it by default.
