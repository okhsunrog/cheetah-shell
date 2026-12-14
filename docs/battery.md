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
