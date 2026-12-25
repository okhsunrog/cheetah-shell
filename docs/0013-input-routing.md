# Gesture ownership and input routing

[Backend adapters](../src/input/backend.rs) translate winit and libinput events.
The compositor decides ownership on press. Movement can resolve a pending
gesture but cannot hit-test a different control just because the finger
crossed a boundary.

## Press and delivery

[Target selection](../src/input/target.rs) reads the displayed scene and
current shell policy. It returns a target without beginning an animation
or sending events. The first unlocked touch and a mouse press use the
same selector. A stale hit can be blocked even when a client is directly
underneath. The lock surface has its own touch route.

The [scene policy](0020-scene-policy.md) supplies the order of both
painting and picking. Volume owns its right edge above the modal power
menu. The menu consumes the rest of the screen including its backdrop.
The wake cover suppresses the banner. The decorative Back indicator
accepts no input. The side status strip and bottom navigation over an open sheet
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
a rejected tap. [Back](../src/gesture/back.rs) starts in the outer 20 logical pixels.
It uses distances in logical pixels on both axes, including in landscape.
A vertical scroll or a joining finger before capture gives the client
the sequence. After 16 logical pixels of predominantly inward motion,
the seat cancels the accepted client touch once. The original finger
owns the gesture until release. Extra contacts cannot activate anything.

At 56 logical pixels the arrow lights up and one pulse is requested.
Returning inside 40 logical pixels disarms it. Crossing the threshold
again on the same drag re-arms without another pulse. Releasing while
armed delivers Back only if the original surface and keyboard recipient
are still valid. A touch that only dismissed a popup has no such route.
Cancelling never resumes the old client stream. The arrow retracts on
the motion clock, using static atlas samples throughout.

The buttons of the player on the cover are a part of the contact with the
cover: a swipe that begins on one still opens it. On the line in the shade
a finger that moves along goes to another place of the track, one that
moves up or down takes the shade.

A press on the notification list resolves the card and the button under it
in the displayed frame. Until release it keeps the notification's number,
the action's key and the revision of that frame. The inbox checks under its
mutex that the notification had the same title and actions then. A new
notification that moves the card, or the next percent of a download, does
not take the tap away. [Notifications](0027-notifications.md) has the
rules.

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

## Competition and handoff

The [gesture arena](../src/gesture/arena.rs) holds the eligible set for
a sequence. A claim retires competitors. Cancellation and completion
are terminal. The explicit navigation handoffs are lift to Overview hold
and hold to carousel. The latter resets velocity history at the hold
point so a preceding flick cannot act as a horizontal fling.

| Start | Candidates and arbitration |
| --- | --- |
| Client edge | Deliver immediately. A vertical scroll or extra finger rules out Back. A winning Back sends one cancel, then consumes remaining contacts until release. |
| Bottom beside handle | Defer a possible app tap while navigation considers lift or switch. |
| Overview card | An upward drag can dismiss the pressed card. A horizontal drag claims the carousel. Removing the card revokes its pending tap. |
| Launcher | Vertical movement opens the drawer. Horizontal movement competes with a tap before paging. |
| Notification list | Sideways on a card takes the card along. Up and down scrolls, and up from the end of the list drags the shade. A press on a moving list only stops it. |
| Settings edge | A vertical scroll replays the original press and time to the list. An inward horizontal motion claims Back. |
| Brightness and volume | Capture immediately. Crossing a sheet or app never transfers that drag. |

[Navigation](../src/gesture/navigation.rs) turns samples, hold timing and
release velocity into motion and a destination. The [deck](../src/gesture.rs)
applies transforms and springs. A closing sheet stops claiming input once
its remaining height rounds to zero pixels.

Use `cheetahctl inspect gesture` to see the current or last decision. It
reports the state, winner, active candidates and retired candidates. Use
`cheetahctl tune` to read test-session parameters and `cheetahctl tune reset`
to restore defaults. Nothing is persisted.

| Name | Default | Range |
| --- | ---: | ---: |
| `hold-ms` | 110 | 20–1000 |
| `travel-dp` | 36 | 4–180 |
| `fling-dp-s` | 1100 | 100–8000 |
| `switch-bias` | 1.2 | 0.25–4 |
| `spring-rate` | 22 | 2–80 |

Navigation snapshots recognition thresholds at press time. The spring
rate affects the next simulation step. Tune from the nested playground
with F10 to select a parameter and F11 or F12 to decrease or increase it.
