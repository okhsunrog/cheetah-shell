# Bluetooth

Settings has a page for Bluetooth, the shade a tile and the status bar an icon while something is connected. All of it is
[BlueZ](https://www.bluez.org/) over the system bus. Sound over Bluetooth is PipeWire's business, files are not sent.

## What the shell does with BlueZ

A task on the [service runtime](0012-service-runtime.md) has a bus connection of its own, not the shared one. A search for
devices and the agent belong to the connection that asked for them, so BlueZ ends both if the shell crashes. The shared
connection also gives up on a call after three seconds, and a pairing waits for people.

| | When |
| --- | --- |
| Adapter, devices and batteries: read once, then followed by signals | always |
| The names of the connected devices, for the tile and the icon | always |
| The lists of the page | while the page is on the screen |
| The search, and being seen by others | while the list is on the screen and Bluetooth is on |

Nothing is polled. Without the page a signal reaches the shell only if a device connects, disconnects or changes its battery.
The signals of players and streams, which come all the time while music plays, are not subscribed to. The interface is woken
only if something it shows has changed.

"On the screen" means uncovered, lit, not under the shade or the drawer, and not behind another application. The search is
`StartDiscovery` with the filter `Discoverable`: BlueZ makes the phone visible for as long as the search runs. The page says
so, with the name that others see.

## The page

- **Your devices**: paired ones, and those that are trusted without a pairing as some gamepads are. In order of their names,
  so a device does not move when it connects. A tap connects or disconnects, a tap while it connects gives up. The gear opens
  the details: another name (an empty one brings back its own), trust, forget.
- **New devices** in the order in which they were seen. A row does not move while the page is open. One whose device has gone
  stays in grey until the page is opened again. Devices without a name are left out. A tap pairs, and a paired device is
  trusted and connected at once.
- **Errors** say what to do where BlueZ gives a reason: no answer, refused, wrong number, too late, the other side has forgotten
  the pairing, blocked by rfkill. An error takes the place of the switch until it is tapped, so the devices do not move for it.

The switch is `Powered` of the adapter. BlueZ does not remember it: after a restart its `AutoEnable` turns Bluetooth on.

## Who may pair

The shell is the default agent (`org.bluez.Agent1`, `KeyboardDisplay`), also for pairings that another device starts.

- **Only the page can say yes.** A question that comes while the page is not on the screen is refused at once. With the cover or
  the PIN up it never is. To pair from a laptop, open the page first.
- **Leaving the page is a no.** So is the display going dark, and any end of the question that is not a tap on its button.
- **A yes counts for the question on the screen.** Each has a number, and a late yes to an earlier one does nothing. In its first
  half second a question takes no yes, it may have come up under a finger.
- **What was accepted is trusted** when its pairing is complete. Until its link ends it may use its services without another
  question. A device that you no longer trust is asked about each time, and letting it in does not make it trusted again.

BlueZ asks to compare a number, to enter one or a PIN, or only whether to pair. It also gives numbers to type on a keyboard. It
does not say when such a number has served, so the shell takes it away when the device is paired, disconnected or gone, or when
the call that began the pairing returns.

The rules of the system bus let only root call the agent. Signals are taken from the owner of `org.bluez` alone.

## In the code

[model.rs](../src/bluetooth/model.rs) decides everything above. Events go in, calls to BlueZ and a view come out. It has neither
D-Bus nor a clock. [bluez.rs](../src/bluetooth/bluez.rs) turns signals and the agent's methods into events and carries out the
calls, each in a task of its own. [bluetooth.rs](../src/bluetooth.rs) puts the view into Slint and changes rows in place, so
that a tap on one is not lost when another changes.

A nested or test session leaves the computer's Bluetooth alone. `CHEETAH_BLUETOOTH=1` lets it use the system bus it is given.
`examples/test-bluez.rs` is a BlueZ without a radio for a private one:

```sh
dbus-run-session -- bash -c '
    export DBUS_SYSTEM_BUS_ADDRESS=$DBUS_SESSION_BUS_ADDRESS CHEETAH_PRIVATE_TEST_BUS=1 CHEETAH_BLUETOOTH=1
    cargo run --locked --example test-bluez & cargo run --locked -- --test-mode'
```

It has a headset, a mouse that is off, and finds devices for each way to pair. `busctl --address=$DBUS_SYSTEM_BUS_ADDRESS call
org.bluez /org/bluez org.cheetah.FakeBluez1 Ask ss dev_00_00_00_00_00_01 RequestConfirmation` plays a device that wants to pair.
The same one serves the test `private_bluez_pairs_connects_and_asks`, which `scripts/check-host` runs on a private bus.
