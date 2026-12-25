# Service runtime and D-Bus connections

The compositor thread drives Smithay, Slint, input and rendering through
calloop. [Services](../src/services.rs) runs a Tokio current-thread runtime
on `cheetah-bus`. It stays inside `block_on` until shutdown so socket and
timer futures continue to make progress while the compositor sleeps.

Settings, Wi-Fi and Battery use a lazily opened system bus. Cloning the
connection shares the socket. Concurrent first requests serialize connection
setup only. A closed connection is replaced on the next request. Do not
retry an ambiguous write automatically. The shared connection has a
three-second method timeout. NetworkManager activation has a separate
overall wait for the connection state. [Bluetooth](0025-bluetooth.md) has a
connection of its own, because its agent and its search end with it.

Requests return owned values to the UI thread via a per-request channel.
The service posts a calloop ping after sending the result or dropping the
sender on failure. The UI can check a pending receiver during normal event
dispatch. There is no 16, 32 or 80 ms timer to check for replies. Periodic
refreshes of visible data, the minute clock, backlight control and
temporary charging policies still have their own deadlines.

The orientation task retains its owner-change subscription. The ambient
light task keeps a dedicated bus connection so that dropping it releases
the claim. Notifications own a session bus name. The media players have a
session connection of their own, which waits for signals and sleeps between
them. PulseAudio calls use
`spawn_blocking` and panel writes use Tokio filesystem operations. These
operations may create auxiliary threads. AccessKit also runs its own
accessibility context. The separate power daemon uses its own Tokio
current-thread runtime with serialized board access.

## System events and preferences

The [monitor](../src/monitor.rs) listens for power_supply events through
udev and link changes through RTMGRP_LINK. It batches notifications for
80 ms before reading sysfs on a blocking worker. The clock aligns to wall
minutes and refreshes the same values in case notifications were lost.
The sampler pauses with the display off and refreshes on wake. RAM and
swap are sampled on entering Overview and every five seconds while visible.
The [session](../src/session.rs) owns separate deadlines for visible content.
[Quick controls](../src/session/controls.rs) refresh sound and wireless
state every five seconds only while the shade or a Settings page that
uses them is visible. Ordered toggles always run. Contiguous absolute
volume changes collapse to the most recent value. Battery details and
Wi-Fi scan results have independent deadlines. Device operations remain
disabled in the playground.

An inotify watch follows the edge-to-edge file across atomic replacements.
If a directory is missing, the watch starts at the nearest existing parent.
The worker installs the watch before reading the file and retries failed
subscriptions after five seconds. The directories of desktop entries have
such watches too. Half a second after a change the worker reads all entries,
and the [catalog](../src/lifecycle/catalog.rs) takes over the difference
without changing the key of an application. A directory behind a symbolic
link that then points elsewhere is not noticed, as after a switch of the
NixOS system profile.

A single [preference writer](../src/services/preferences.rs) serializes
display, language, wake cover, status bar, quiet mode, shortcut and inset
changes. It coalesces adjacent display values within a batch. List edits
use a directory lock across read, modify and atomic rename, with a bounded
wait for a concurrent session. Normal shutdown drains the queue.

The UI applies persisted language, wake cover, status bar and shortcut
changes after acknowledgement. Repeated taps toggle the last requested
value while earlier operations are in flight. Errors keep the prior
persisted value and use the existing localized notices. Display and quiet
mode apply immediately and log persistence failures. Inset changes reach
the compositor through the same file watch as external edits.

## Feature graph

`zbus` 5.19 defaults to `async-io` and `blocking-api`. The shell disables
both defaults and requests `tokio`. It also disables the defaults on
`accesskit_unix` and selects its Tokio backend. With the locked versions,
AccessKit, atspi-common and atspi-proxies still request `zbus/async-io`
directly. Cargo merges those requests. The `blocking` crate appearing
under that feature is distinct from the `zbus/blocking-api` feature.

With both backends compiled, zbus 5.19 selects a connection executor by
checking for a Tokio runtime at construction time. Construct and drive all
service connections in a Tokio task. Enabling Tokio's multithread support
through zbus does not by itself start a multithread scheduler.

## Verification

Run the following inside the development shell. The reconnect test only
uses a temporary bus and does not change host settings.

```sh
cargo tree --locked --target aarch64-unknown-linux-gnu -F phone -e normal,features -i zbus
cargo test --locked --bin cheetah-shell services::tests
dbus-run-session -- bash -c 'DBUS_SYSTEM_BUS_ADDRESS="$DBUS_SESSION_BUS_ADDRESS" CHEETAH_PRIVATE_TEST_BUS=1 cargo test --locked --bin cheetah-shell reuse_and_reconnect -- --ignored'
dbus-run-session -- bash -c 'CHEETAH_PRIVATE_TEST_BUS=1 cargo test --locked --bin cheetah-powerd private_bus_policy_roundtrip -- --ignored'
```

The pointer checks exercise Wi-Fi and audio with private providers.
The `system` variant exercises notifications. Neither test runs the real
power daemon or requires physical sensors.

## Application startup

The launcher starts tile motion immediately. Profile directory creation,
process startup and reaping run on the service runtime or a blocking
worker. The [application registry](0021-application-lifecycle.md) keeps a
start receiver and a child exit receiver per run, in sequence. Dismissing
the tile revokes its outstanding activation token. The process continues
and a later exit is still observed. The eight-second mapping timeout
includes startup. Startup errors return through the existing launch notice.

The application catalog and initial preferences are read during startup.
During interaction the [icon cache](../src/shell_ui/icons.rs) queues each
missing name once and uses the app initial as a placeholder. One background
batch at a time resolves theme paths and decodes icons. Only owned RGBA
pixels cross threads. The compositor builds the Slint images and marks
the affected tiles dirty. SVGs are rasterized with a 192-pixel long edge.

## Waiting for system transitions

For Wi-Fi activation subscribe to the active connection's
[StateChanged signal](https://networkmanager.pages.freedesktop.org/NetworkManager/NetworkManager/gdbus-org.freedesktop.NetworkManager.Connection.Active.html)
before reading its state. The device's own StateChanged signal has the reason of a failure and comes
before the connection gives up. The timeout of 75 seconds is longer than
NetworkManager's own for the access point and the address, so its reason
arrives. The visible network
list has its own refresh interval. Telemetry on visible Battery pages still
samples powerd once a second when available.

Sleep in the [power menu](../src/power_menu.rs) starts the [manual sleep state machine](../src/sleep.rs).
Service replies drive the external power check, panel wait and one logind
request. The service checks panel progress at 40 ms intervals for at most
three seconds while blanking. The compositor has no polling deadline for
this. Power cancels a pending check. Recheck both the panel and power after
opening D-Bus and before `SuspendWithFlags`. Failure restores the panel if
necessary and is never retried automatically. Tests inject operation
replies and never suspend the host. Restart and Power off are one logind
`Reboot` or `PowerOff` call each, not interactive and never repeated. An
accepted call keeps the menu busy for at most 30 seconds, a refusal shows
for three. Only the native session sends any of the three.
[Sleep when idle](0025-idle.md#sleep-when-idle) has a state machine of its own, which does
ask again.
