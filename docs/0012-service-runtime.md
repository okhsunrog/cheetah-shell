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
overall wait for the connection state.

Requests return owned values to the UI thread via a per-request channel.
The service posts a calloop ping after sending the result or dropping the
sender on failure. The UI can check a pending receiver during normal event
dispatch. There is no 16, 32 or 80 ms timer to check for replies. Periodic
refreshes of visible data, the shell status timer, backlight control and
temporary charging policies still have their own deadlines.

The orientation task retains its owner-change subscription. The ambient
light task keeps a dedicated bus connection so that dropping it releases
the claim. Notifications own a session bus name. PulseAudio calls use
`spawn_blocking` and panel writes use Tokio filesystem operations. These
operations may create auxiliary threads. AccessKit also runs its own
accessibility context. The separate power daemon uses its own Tokio
current-thread runtime with serialized board access.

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
