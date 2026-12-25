# Battery settings

The Battery page uses the system bus service `org.cheetah.Power1` at
`/org/cheetah/Power1`. The phone package contains both the unprivileged
compositor and the `cheetah-powerd` process. The Cheetah NixOS configuration
installs the bus policy for the session owner and root. Keep the kernel
updates, service and shell in the same generation.

- `Snapshot()` returns two dictionaries, string to signed 64-bit integer and
  string to string. A missing key means unavailable. The UI requests updates
  about once a second only while the battery pages are visible.
- `SetOption(sx)` accepts a named setting and an integer. The service validates
  the key, range and write readback. It never accepts a path from the caller.
- `profile` selects power-saver (0), balanced (1), or performance (2) through
  the system power profiles daemon. The board watcher still owns CPU/GPU policy.
- `limit` is the stop percentage (50–95), `gap` is the number of percentage
  points before resuming (1–15), and `enabled` applies that pair. The UI offers
  gaps of 2, 5 and 10. Defaults are 80 and 75 percent. `qi` and `pps`
  control the wireless selector and the PCA9468 direct-charging path.
  Boolean values are 0 and 1. Preferences live in /var/lib/cheetah-powerd/policy.
- `pause` inhibits charging, and `once` temporarily lifts the stop percentage
  to 100. They are mutually exclusive. Disconnecting all sources for three
  consecutive two-second checks clears either override. Reaching full charge
  also clears `once`. A daemon restart restores the saved policy.
  The kernel continues to enforce voltage, current and temperature restrictions.

Power supply fields use Linux units (µA, µV, µAh, tenths of °C). Thermal
zone readings are in milli-°C. Type-C capability fields carry mV, mA and mW.
The PD contract describes a request. Only the PCA9468 input ADC or the M5
input-current channel describes actual wired consumption. Battery power is
signed net power. Qi output is measured at P9412, downstream of the pad.
A PD 3.x cable with a recognized identity VDO layout can report ratings.
Do not infer cable identity from adapter capabilities. `contract_rdo` is
published by the local TCPM update after PS_RDY. On older kernels the page
does not guess which PDO was selected.

TODO: battery and charging history graphs.

## Without opening the page

- A connected charger gives a click as strong as that of the power menu, also in the dark. On a wireless pad it comes when
  the pad delivers power, not when the phone touches it. feedbackd's silent profile turns it off.
- At the charge limit the gauge reports "Discharging". The status bar, the shade and the cover go by the chargers instead
  and say that the phone is plugged in.
- At 20 and at 5 percent the shell sends a [notification](../src/low_battery.rs), once per level. A charger takes it back.
- The main card has the time until the battery is empty, or until it reaches the target. The gauge estimates it from the
  present current and counts to 100%, a lower target gets its share of that time.

In the dark the shell reads the battery only when the kernel reports a change: every percent, and every cable.

## Pages and diagnostics

The Settings icon and the gear in the shade open the same in-process task.
The main Battery card shows signed cell power, voltage, temperature, source,
target and current status. The profile selector uses the existing system
service. Power saver, Balanced and Performance do not disable battery or
charger thermal protection.

| Page | Interpretation |
|---|---|
| Charging settings | Set the upper limit in steps of five percentage points. The lower value is the percentage at which a completed hold can resume. A wired pause keeps the system powered from the adapter. On Qi a pause removes the wireless load. |
| Readings | Distinguish battery current, the input ADC, configured limits, temperatures and thermal level. VRECT is the receiver rectifier voltage. VOUT × IOUT is receiver output power. |
| Battery health | The capacity estimate uses full charge divided by design capacity. M5 cycle counts must already be in whole cycles. A dash indicates missing telemetry. |
| USB Power Delivery | Visible with a PD sink contract. The source list belongs to the partner. The second list describes Pixel sink capabilities. An asterisk marks a power-limited APDO. |
| Port and cable | Distinguish port, power adapter and cable identities. Zero is a valid reported identifier. Missing identity does not prove a cable lacks a marker. |

For a read-only snapshot on the phone run the following command as the
session user or root.

```sh
busctl --system call org.cheetah.Power1 /org/cheetah/Power1 org.cheetah.Power1 Snapshot
```

The [daemon](../src/bin/cheetah-powerd.rs) reads sysfs and the standard
power profile service. The [UI model](../src/battery.rs) uses the pinned
usbpd fork for RDO position and supported cable VDO layouts. The
[Slint page](../ui/settings.slint) uses the same translation catalog as
the rest of Settings. The service must await nested D-Bus requests
asynchronously. Blocking on its own bus executor previously stalled Snapshot.

| Snapshot data | Source and units |
|---|---|
| `bat.*` | max170xx_battery, including cycle_count, charge_full, charge_full_design, charge_now, time_to_empty_now and time_to_full_now in seconds |
| `usb.*`, `wcin`, `wcin_limit` | MAX77759, including M5 input current, WCIN state and WCIN input ceiling in µA |
| `rx.*`, `dc.*` | P9412 and PCA9468. Receiver exceptions to the normal Linux units are vrect_mv and negotiated_mw |
| `pd.*`, `source.N.*`, `sink.N.*` | TCPM contract and Type-C capabilities. Object numbers start at 1. The daemon drops PD samples if the contract changes during enumeration |
| `partner.*`, `cable.*` | Separate identity words read from the Type-C devices. E-marker ratings are declarations, not throughput tests |
| `profile`, `enabled`, `limit`, `gap`, `qi`, `pps`, `paused`, `once` | Effective profile, preferences and temporary state |

A fixed PD example is RDO `0x230370dc` for PDO 2, 9 V at 2.2 A. A PPS
example is `0x63036231` for APDO 6, 8.66 V at 2.45 A. TCPM voltage_now
and current_now describe the request. An active PPS contract has online=2.
A PPS-capable adapter can remain on a fixed contract. With the verified
PD 3.0 power brick the updated kernel negotiated VCONN and queried the
cable itself. Marker `0x00082042` advertised a passive 5 A, 20 V cable,
USB 3.2 / USB4 Gen 2 and no EPR.

## Verification

Run `nix develop -c cargo test --locked --features phone --bins` from
this checkout. The 2026-12-14 run passed 68 shell tests and three service
tests. For a device check, exercise both languages, back navigation, all
profiles and threshold readback. Check that Pause clears after unplug,
that a one-time override leaves the stored limit unchanged, and that
moving between USB and Qi clears the old source details. Restore the
user's profile, language and thresholds. Confirm the system service is
running from the current generation. The dev build on a desktop without
the board service should report that telemetry is unavailable.
