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

Ordinary clients still receive XDG shell, text-input-v3, the seat and
`denial_text_input_panel_v1`, which only reports back to its own client.
They can see whether the display is lit, and not change it. The program of
droidloom is one of them: its name says that its windows are
[Android's](0024-android-windows.md), and gives it no access.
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

Squeekboard starts automatically, and [again](0023-keyboard.md) if it ends. List additional trusted layer-shell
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

## Optional session lock

Set `services.cheetah-shell.locker` to an absolute, trusted foreground
locker executable with authentication configured for the session user.
For arguments use a wrapper that ends in `exec`. The service sets
`CHEETAH_LOCKER`. The default is unset and provides no authentication.
The built-in swipe cover and [its PIN](0022-pin.md) are independent. Power
and manual sleep behavior are unchanged.

The native [supervisor](../src/runtime/locker.rs) subscribes to
[logind](https://www.freedesktop.org/software/systemd/man/latest/org.freedesktop.login1.html)
for the session containing the compositor PID. An explicit Lock request
switches to protected output and clears desktop focus before starting
the helper. An Unlock signal cannot release the Wayland lock.

The [protocol owner](../src/server/lock.rs) receives the
[locked event](https://wayland.app/protocols/ext-session-lock-v1) after
the matching protected frame completes. If the owner disappears before
or after confirmation, the next scene is black and input is revoked.
A replacement gets a fresh connection and must wait for its own protected
frame. Only the current confirmed locker can unlock the session.

The helper has ten seconds to bind and request the lock. Retry delay
starts at 250 ms and doubles up to fifteen seconds. A broken or missing
locker can therefore leave the session black indefinitely. Verify the
helper and authentication on a development session before enabling this
option. The supervisor cannot recover a live but unresponsive owner.

## Focus, grabs and activation

[The seat](../src/server/seat.rs) records the serial of the latest
delivered touch, pointer button or keyboard press. A popup grab must
match the seat, client, focus and a recent press. The
[activation policy](../src/server/activation.rs) allows one client-issued
token per such press with a ten-second lifetime. A target can be waiting
for its initial map. Dialogs activate their root task. Unmapping the
target cancels pending activation, including when the same wl_surface
will be reused. Unknown and consumed tokens have no effect.

Tokens created by the shell for application startup can survive a
normal focus change. Clearing the seat at display blank or lock entry
also invalidates those tokens. Tests in
[the Wayland fixture](../src/server/fixture/activation.rs) issue and
redeem tokens over the actual protocol.

## Keyboard interactivity

Only the top and overlay planes can take keyboard focus. The frontmost
displayed exclusive layer wins. An on-demand layer takes focus after
a pointer press or first touch on that layer. Pressing the application
returns keyboard focus. A passive keyboard receives its native touch
sequence above the drawer without stealing the editor's keys. Edge
gestures inside a panel cannot send Back to an application underneath.

A new layer must be in the displayed snapshot and still be mapped before
it can receive keys. Removal or withdrawal of keyboard interactivity
revokes focus immediately. A press on a stale panel is consumed. The
session lock, cover and shade take precedence. Layer focus can change
without replacing the active task or cancelling the initiating touch.

## Transient windows

The compositor groups XDG transients into their root task. It uses
`xdg-dialog-v1` modal hints to order the modal subtree above non-modal
siblings. Root and sibling pixels remain visible outside that dialog
but cannot receive the press. Changing modal ownership revokes the old
route before another layout or presentation can finish. New hits need
the same modal owner in the displayed frame. A change to the input map
alone can be published without submitting pixels.
