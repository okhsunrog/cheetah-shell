# Gesture ownership and input routing

The compositor decides ownership on press. Movement can resolve a pending
gesture but cannot hit-test a different control just because the finger
crossed a boundary.

## Press and delivery

[Target selection](../src/input/target.rs) reads the displayed scene and
current shell policy. It returns a target without beginning an animation
or sending events. The first unlocked touch and a mouse press use the
same selector. A stale hit can be blocked even when a client is directly
underneath. The lock surface has its own touch route.

The visible volume control, cover and banner take precedence over normal
content. The side status strip and bottom navigation over an open sheet
are evaluated before the sheet body. Fullscreen reserves a narrow strip
measured from the physical top for the shade. The rest of the hidden
status area can receive application input.

[InputRouter](../src/input/router.rs) tracks touch slots. A shell gesture
has one controlling slot. A client gets native touch events, including
additional fingers. A mouse press on client content generates pointer
motion and a button press. A pending bottom-strip tap beside the handle
can be replayed on release using its original device type. Loss of focus
revokes that pending tap.

## Motion and cancellation

[Recognition](../src/input/recognition.rs) tracks movement and the first
decisive launcher axis. Moving back to the starting point does not restore
a rejected tap. The recognizer for Back observes a single client touch
from either edge. A vertical scroll or a second finger disarms Back for
the rest of that sequence. If Back wins, the router queues touch cancel
before the Back key and drops later motion and release from that slot.

## Release and execution

[Release policy](../src/input/release.rs) reads the contact and current
shell state and returns a `Finish` value. Its two parts describe how to
end the drag and which action to deliver. For example, tapping a card
header cancels deck motion and dispatches a tap only if the original
card control still resolves. A replacement banner cannot receive a press
that began on another notification.

Cancellation has its own exhaustive match on the contact. It can restore
motion, release a pressed button or cancel a Settings touch. It never
interprets the last coordinates as a tap or swipe.

[ShellState::apply_finish](../src/input.rs) applies motion first, then
delivers the action synchronously on the compositor thread. Deferred
client taps retain the input device, touch slot and timestamps. The
[deck](../src/gesture.rs) owns card physics and settling. No service task
or round trip to a client is involved in choosing an action.

## Checking changes

Run the following inside the development shell.

```sh
PROPTEST_CASES=4096 cargo test --locked --features phone --bin cheetah-shell input::
```

The [sequence test](../src/input/sequences.rs) mixes motion, multiple
contacts, cancellation, rotation and window changes. It checks slot
ownership and geometry without specifying a preferred final page.
Use the control and pointer checks in the [README](../README.md) to
exercise the rendered scene and Wayland clients.
