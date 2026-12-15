# Wayland access

[Client admission](../src/server/clients.rs) assigns an immutable role to
each connection. The global filters use the role from server-side client
data. An application ID, layer namespace, executable name, PID or sandbox
attribute grants no additional access.

| Connection | Security context manager | Layer shell | Input method and virtual keyboard | Session lock |
| --- | --- | --- | --- | --- |
| Desktop socket, including applications launched from Home | yes | no | no | no |
| Security context listener | no | no | no | no |
| Internal editor | no | no | no | no |
| Squeekboard | no | yes | yes | no |
| Configured panel | no | yes | no | no |
| Configured locker on the native output | no | no | no | yes |

Ordinary clients still receive XDG shell, text-input-v3 and the seat.
The shell hands each trusted helper a connected Unix socket via
[WAYLAND_SOCKET](https://wayland.freedesktop.org/docs/html/apb.html)
on standard input. A second connection through WAYLAND_DISPLAY carries
only ordinary desktop permissions. A helper must use its inherited
connection and keep the socket private. The editor uses a socket pair
directly.

A sandbox launcher can use
[security-context-v1](https://wayland.app/protocols/security-context-v1)
to create a restricted listener. The listener stops accepting connections
when its lifetime descriptor closes. The sandbox must hide the original
socket. These rules control Wayland globals only. Process containment,
file access and D-Bus permissions are separate concerns.

## Native integration

Squeekboard starts automatically. List additional trusted layer-shell
executables in `services.cheetah-shell.layerClients`. Each entry is an
absolute executable path. Use a wrapper with `exec` for arguments.
The default list is empty. The native session passes the paths in
`CHEETAH_LAYER_CLIENTS`. Ordinary layer clients that previously connected
directly must be configured here.

## Tests

`cargo test --locked --bin cheetah-shell server::fixture::access` checks
the actual registry for each role and the lifetime of a restricted
listener. The optional Squeekboard test requires a private session bus.
It uses a socket pair and a deliberately nonexistent display name.
