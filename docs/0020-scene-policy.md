# One policy for the whole display

A single mutable state for every subsystem would mix three different times.
A finger can be on frame A while a modeset for frame B is pending and the
user has already requested C. Keep the three versions distinct. Give each
fact a single writer, then derive the decisions that must agree.

```mermaid
flowchart TD
    wm[Tasks and gestures] --> state[ShellState]
    lock[Wayland lock owner] -->|read only| state
    state --> policy[Policy]
    policy -->|revoke immediately| seat[Seat and input router]
    policy --> sample[ShellFrame]
    committed[Committed client geometry] --> sample
    sample --> snapshot[SceneSnapshot]
    snapshot --> plan[Paint plan]
    plan -->|client only| direct[DirectScanout candidate]
    plan -->|shell drawing| compose[Composition]
    direct -->|import refused| compose
    compose --> pending[Pending frame]
    direct -->|accepted| pending
    pending -->|completion| shown[Displayed snapshot]
    shown -->|pick front to back| seat
    shown --> access[Accessibility and inspection]
    seat -->|next interaction| wm
```

Protected output bypasses the desktop branch. It can show the lock surface
or black. Losing the lock owner never restores desktop input.

## Ownership

| Fact | Writer | Readers |
| --- | --- | --- |
| Task lifetime, ordering and navigation progress | [WindowManager](../src/wm.rs) and its lift | Layout, launch and focus resolution |
| Launch, process, mapped roots and prior session entries | [Applications](../src/lifecycle.rs) | Launcher, recovery cards and memory policy |
| Active launch grant | [Opening](../src/launcher.rs) while expanding or waiting | Wayland activation and window selection |
| Rotation preference | [RotationMode](../src/display.rs) in ShellState | Both settings controls, preference writer and output geometry |
| Requested, committed and fullscreen geometry | [LayoutTransaction](../src/layout_transaction.rs) | Layout waits and frame preparation |
| Wake cover and panel blanking | [ShellState](../src/state.rs) screen transitions | Policy, power and service scheduling |
| Authentication and protocol owner | [Lock](../src/server/lock.rs) | The shell has a read-only view of the same phase |
| Keyboard recipient and eligible client trees | [Policy](../src/policy.rs), a pure projection | Focus adapter, layer selection, desktop snapshot, event routing |
| Current contacts and gesture ownership | [InputRouter](../src/input/router.rs) | Gesture feedback and event delivery |
| Accepted Wayland contact and Back recipient | [Seat](../src/server/seat.rs) | Wayland event delivery and revocation |
| Displayed geometry, grant and layer order | [Presentation](../src/presentation.rs) publishes [SceneSnapshot](../src/snapshot.rs) | Press selection, accessibility, inspection and frame comparisons |
| Buffer lifetime and completion | [Output](../src/transaction.rs) | Native backend and presentation |
| Notification identities, commands and expiry | [Inbox](../src/notifications.rs) | The list on the shade, the banner and the cover. Taps come back with a revision and an action key |
| Places of the cards, scroll and swipe | [List](../src/notifications/list.rs) | Frame sampling, press selection and accessibility |

The seat records what was actually delivered. A proposed client press can
instead dismiss a popup. The distinction matters when the finger later
turns the interaction into Back. Likewise, keyboard focus and the active
task differ while a sheet covers a running application.

## Resolve, sample, submit, publish

1. Calloop receives input and service completions. A new lock or modal can
   revoke the old recipient immediately. A new hit target must wait for a
   displayed frame. Power off, seat loss and geometry invalidation cancel
   unfinished contacts.
2. [Session](../src/session.rs) delivers UI input and applies actions. The
   service thread sends values back to the event loop. Wayland commits and
   the layout barrier determine which client geometry can participate.
3. [Policy](../src/policy.rs) resolves the display surface, seat owner,
   keyboard destination and client grants from that state. It can be read
   between frames, including while the output is busy. It has no timers,
   D-Bus calls or side effects.
4. [ShellFrame](../src/layout.rs) freezes the policy, task identities,
   surfaces, scale, transforms, menu cells and notification generation.
   Snapshot construction consumes those placements directly. A reorder
   after sampling cannot substitute whichever window now occupies a slot.
5. [Plan](../src/scene.rs) walks the policy's planes back to front.
   [Picking](../src/input/target.rs) walks the same order from the front.
   The floating [stack](../src/system.rs) repeats that pattern within the
   system plane. An opaque pixel need not accept input. A modal backdrop
   blocks hits even where it is translucent. A decorative arrow is visible
   and has no input region.
6. [PreparedFrame](../src/runtime/frame.rs) has separate protected and
   desktop variants. The former has no shell paint plan. The latter can
   produce a direct-scanout candidate only when its actual commands contain
   no shell drawing and the visible Wayland trees admit one fullscreen
   root. A new drawing command defaults to composition. The phone still
   verifies transform, buffer, opacity, geometry, import and the KMS test.
7. A rejection leaves the last displayed snapshot intact. Only a completed
   submission publishes the new target map. Unchanged pixels can receive an
   input-only metadata update. A layout deadline cannot retire a buffer or
   acknowledge a lock.

## Why independent overlays work

Consider a fullscreen application with a modal menu and volume slider.
The underlying task stays active, the keyboard belongs to the shell and
the application has no touch grant. The slider is a transient local
target above the menu. It neither replaces the task nor owns keyboard
focus. The renderer sees a dimmer, three menu sprites and one slider.
A tap on the slider belongs to it, a tap on a menu cell remains in the
menu and a tap outside the cells hits the modal backdrop. Expiring the
slider removes one layer. The menu remains, so composition is still
required. Closing the menu makes the client eligible again only when the
remaining scene can be presented intact.

The two important distinctions are lifetime versus stacking and
visibility versus authority. Model mutually exclusive *phases* with an
enum, such as an idle, dragging or retracting Back gesture. Model
independent lifetimes as separate values. Derive access grants from the
resulting state instead of storing a list of pairwise exclusions.

## Adding a surface

Choose one owner for its lifetime. A non-modal transient and a modal
dialog can coexist. Avoid a mode for each combination. For a floating
surface add a typed layer with its sampled bounds. Place it once in the
stack. Handle its paint and hit semantics in the exhaustive matches.
Update the policy only if it takes focus or revokes an existing grant.
If actionable, include an accessibility projection and use a stable
identity through release. A pressed row that disappears must never hand
the action to its replacement.

Check both directions of a transition, including a pending and rejected
frame. For a drawn overlay, verify that direct presentation stops and
resumes on dismissal. For a transparent region, verify the actual recipient.
For a service-backed action, change the model between down, up and dispatch
and check the emitted command. A unit test for a recognizer alone cannot
establish any of those properties.

## Choices informed by other compositors

- [Sway applies a transaction, arranges the scene and rebases the cursor](https://github.com/swaywm/sway/blob/master/sway/desktop/transaction.c#L735-L793).
  [Hit testing](https://github.com/swaywm/sway/blob/master/sway/input/cursor.c#L39-L60)
  traverses the scene in reverse. Cheetah keeps its extra physical
  presentation boundary because a successful atomic request can still
  be waiting for a flip.
- [KWin resolves stacking constraints in Workspace](https://github.com/KDE/kwin/blob/master/src/layers.cpp#L94-L120).
  Its [input path](https://github.com/KDE/kwin/blob/master/src/input.cpp#L3459-L3500)
  tests the stack in reverse and checks eligibility. Its
  [scene](https://github.com/KDE/kwin/blob/master/src/scene/workspacescene.cpp#L402-L448)
  proposes hardware layer assignments. Cheetah has a single primary plane.
- [Niri orders its state refresh](https://github.com/YaLTeR/niri/blob/main/src/niri.rs#L839-L880),
  [coordinates client updates](https://github.com/YaLTeR/niri/blob/main/src/utils/transaction.rs)
  and [passes render elements to Smithay](https://github.com/YaLTeR/niri/blob/main/src/backend/tty.rs#L1761-L1806).
  Keep layout waits separate from native display completion. Derive
  scanout from the rendered content even with Cheetah's custom DRM path.
- [Mutter synchronizes actor stacking](https://github.com/GNOME/mutter/blob/main/src/compositor/compositor.c#L743-L831).
  [GNOME Shell's modal scope](https://github.com/GNOME/gnome-shell/blob/main/js/ui/main.js#L689-L790)
  coordinates input grab, focus restoration and unredirect inhibition.
  [Message actions](https://github.com/GNOME/gnome-shell/blob/main/js/ui/messageList.js#L716-L788)
  belong to a notification object. Cheetah uses a generation check across
  the Slint and D-Bus boundary.
- [Phosh puts system modals on the overlay layer](https://gitlab.gnome.org/World/Phosh/phosh/-/blob/main/src/system-modal.c#L128-153).
  Phoc uses that category for [input](https://gitlab.gnome.org/World/Phosh/phoc/-/blob/main/src/desktop.c#L290-314)
  and [direct output](https://gitlab.gnome.org/World/Phosh/phoc/-/blob/main/src/output.c#L446-488).
  A category can cross a process boundary or be a Rust type.
- [Marathon](https://github.com/patrickjquinn/Marathon-Shell/blob/main/shell/qml/MarathonShell.qml#L87-L132)
  illustrates the cost of maintaining a separate dismissal priority list.
  Its [gesture tracker](https://github.com/patrickjquinn/Marathon-Shell/blob/main/shell/src/services/gesturetracker.cpp#L180-L210)
  distinguishes tracking, release and settling. Its
  [touch sampler](https://github.com/patrickjquinn/Marathon-Shell/blob/main/shell/src/services/touchresampler.cpp#L242-L263)
  treats client-owned sequences separately. Cheetah leaves client timing
  alone and samples shell animation on the compositor motion clock.

Marathon's most relevant split is between [Tasks](https://github.com/patrickjquinn/Marathon-Shell/blob/main/crates/marathon-shell-native/src/tasks.rs#L1-L10),
[UI properties](https://github.com/patrickjquinn/Marathon-Shell/blob/main/crates/marathon-shell-native/src/ui.rs#L139-L154)
and [session state](https://github.com/patrickjquinn/Marathon-Shell/blob/main/crates/marathon-shell-native/src/session.rs).
Its [event-loop wiring](https://github.com/patrickjquinn/Marathon-Shell/blob/main/shell/main.cpp#L1638-L1652)
coalesces related property changes before updating the task model. Its
[lifecycle](https://github.com/patrickjquinn/Marathon-Shell/blob/main/crates/marathon-shell-native/src/tasks/lifecycle.rs#L16-L49)
also tracks an epoch to invalidate obsolete work. In Cheetah the analogous
boundary is the end of event delivery, followed by projection from one
state. A service reply or model replacement must still be checked against
the intent that created it. The inbox revision is one example.

[Application lifetime](0021-application-lifecycle.md) applies this rule to
mapping, focus, recovery and background clients. A window that can still
be seen on the display remains visible to the client until presentation
completes, even if navigation has already selected another application.
