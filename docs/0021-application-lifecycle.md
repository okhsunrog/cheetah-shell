# Application lifetime, background work and reopening

[Scene policy](0020-scene-policy.md) decides what a person can see and
operate. [Applications](../src/lifecycle.rs) observes launches, process
exits and window topology. A child can run before its first window, keep
running after a window closes or supply several windows. A card can also
exist while there is no running application. Model these lifetimes
independently.

## Ownership and identity

| Identity | Meaning | Ends when |
| --- | --- | --- |
| Desktop entry ID | A name to resolve against the installed catalog | The entry disappears or can no longer be launched |
| `AppKey` | Position in the session's immutable catalog | The shell exits |
| `RunId` | One Activate or New Window request | Its delivery, supervised process, live roots and wait for a window have all ended |
| `WindowId` | A specific XDG mapping | Unmap or destruction |
| `TaskId` | A card in this session | Removal from the deck |

[WindowManager](../src/wm.rs) owns card order and navigation. The
[application registry](../src/lifecycle.rs) answers which program a root
belongs to. The UI and registry share one immutable [catalog](../src/lifecycle/catalog.rs).
The translated launcher sorts a separate list of indices. Changing the
language cannot change a program's command, actions or identity.

A program may have several processes, a process may map several windows,
and a launch may be handled by a process started earlier. Each mapped root
holds at most one binding. [Dialogs](../src/server/windows.rs) use the
root's card. Each unmap ends a WindowId even if the same surface is reused.

| Source of the association | Evidence available to the registry | What it permits |
| --- | --- | --- |
| `child` | The ordinary Wayland peer PID matches a running child and the connection is new enough | Navigation, history and possible recovery after an abnormal exit. Reclaim still requires an owned scope. |
| `scope` | A worker found the peer in the pinned cgroup of a launch, including after a wrapper exited | Navigation and history. No authority to reclaim from the helper. |
| `dbus` | A live pidfd pins the process that sent the activation reply | Navigation and history. Closing a service connection gives no exit status. |
| `activation` | The client redeemed the current one-use launch token on a mapped root, or [Android named the window](0024-android-windows.md#launches-and-names) of the launch | Select that window and remember the launch. A different confirmed binding cannot be overwritten. |
| `connection` | Another root in the same live Wayland connection has an unambiguous binding | Associate sibling windows without extending process privileges. |
| `reported` | A client reports a matching desktop ID or an unambiguous alias | Label the card and allow an explicit tap to return to it. No control over history, launch completion or resources. |

The [binding pass](../src/lifecycle/windows.rs) runs on topology changes
and launch events. Membership results refer to mapping IDs and launch IDs.
Replacing the set of roots drops the old receiver. An ordinary frame never
reads cgroup files. An exact desktop ID takes priority over normalized
names, StartupWMClass and the Chromium desktop aliases. A collision between
aliases yields no guess. A program without evidence remains a standalone
window with normal input and presentation.

## Choosing and starting a window

An ordinary icon tap chooses the confirmed window most recently displayed
in the foreground. The first mapped root breaks a tie between windows
that have never been shown. A pending request for the same application
and action is reused. If neither exists, a reported match is eligible
unless the user is restoring a saved card. A new launch is the last step.
Rejected frames, thumbnails and keyboard focus changes cannot change this
order. The order of cards stays independent of the user's visit order.

**New window** appears in a live card's menu only when the desktop entry
declares a launchable `new-window` action. The launch records the identities
of existing roots. A new mapping on the original process can complete it.
A short-lived second browser command can therefore exit successfully
before the new window maps. The first browser keeps its original ownership.
The menu's action list drives the Slint rows, their hit area and the set of
commands accepted by the session.

On the phone a `DBusActivatable=true` entry uses the
[desktop application interface](https://specifications.freedesktop.org/desktop-entry/latest/dbus.html).
[The adapter](../src/launcher/bus.rs) calls `Activate` or
`ActivateAction("new-window", [], platform_data)` and passes the Wayland
activation token as `activation-token`. The well-known name routes the call.
The unique reply sender supplies the credentials. Without a ProcessFD from
the bus, the adapter opens a pidfd and rechecks the sender's PID. Failure
to identify a responder leaves token activation available.

If the bus is unreachable before sending, or the service, object or method
is unavailable, the launcher can run the declared Exec command for that
action. A timeout, denial or lost reply never triggers a second execution.
Nested sessions default to Exec to avoid routing an activation to the host.
Enable `CHEETAH_DBUS_ACTIVATION=1` only with a session bus whose activation
environment points to the nested socket. Set it to `0` to disable this
transport. The test server and playground never start applications.

## Launch and recovery

The [opening animation](../src/launcher.rs) holds a RunId. Its expanding
and waiting phases can carry a focus grant. Choosing a window changes its
phase to revealing, which holds only the fade start time. Dismissal drops
the grant too. The server retires unused tokens before dispatch and
rechecks an already-consumed token before it activates a window. The
launcher and the [service runtime](0012-service-runtime.md) retain process
ownership after the animation ends. A late first mapping can enter the deck
without taking over Home. The tile times out after eight seconds, or later
[while Android starts](0024-android-windows.md#launches-and-names). While
the original child is still running and has yet to map its first window,
another tap waits for it again. After a successful wrapper exit or D-Bus
delivery, deduplication without a window lasts for the remainder of the
original eight seconds. Dismissing the animation revokes the token.
An initial command can supply the first automatically focused window of
a session. Once a launcher request has been made, mapping into an empty
deck requires explicit activation even after a timeout.

| Event | Deck transition |
| --- | --- |
| Process starts, no mapped window yet | Keep the pending launch separate from the deck |
| A matching root maps | Show a live window with a new task ID |
| One of several roots disappears | Keep the others and their task IDs |
| Client declines close | Keep the live task until unmap |
| Normal exit or a prompt response to the user's close | Remove the task |
| Abnormal process exit and loss of the last mapped window | Offer an inert **Tap to reopen** card |
| Next session with saved, installed entries | Start on Home and offer one card per saved application |
| Tap a saved card or select Reopen app | Use the regular launcher, including its token and error handling |
| Swipe away a saved card | Remove the saved entry without contacting any process |

The wait result can arrive before or after unmap. A three-second grace
period associates a late abnormal result with a disappearing window.
A failed exec or a helper that never mapped produces no recovery card.
The same interval limits how long a user close counts as intentional.
A crash is never inferred solely from a disappearing surface.

The native session stores up to twelve distinct desktop IDs, most recently
presented first, with at most one saved entry per application, in
`$XDG_STATE_HOME/cheetah-shell/tasks-v1.json`, defaulting to
`~/.local/state/cheetah-shell/tasks-v1.json`. The ordered preference
writer uses a private temporary file and an atomic rename. The reader
bounds input, drops unavailable entries and resolves the rest against
the current catalog. No command line, PID, activation token, title,
screenshot, document or password is stored. An application is responsible
for restoring its own internal state. A saved card never launches at
startup and never reuses an earlier Wayland handle.

The NixOS module enables history by default. Set
`services.cheetah-shell.restoreTasks = false` to disable loading and
writing that file. Existing files are left in place. For manual sessions
use `CHEETAH_RESTORE_TASKS=0` or `1`. The default is off when nested.
The standalone server and playground cannot launch programs from the UI.

While an application starts, [the shell asks the kernel](../src/burst.rs) for
higher CPU clocks, until a second after its window is there. Without
`/dev/cpu-burst` nothing happens.

**Settings → Apps → Stop** ends an application without asking it. The shell
writes to `cgroup.kill` of the scopes it has made for its launches, and kills
the programs behind its other windows. Their cards do not come back as a crash.
The windows of an Android application are closed instead: they all belong to
droidloom's one program.

## Visibility and pressure

[Visibility](../src/lifecycle/activity.rs) protects windows in both the
displayed scene and the upcoming layout. During a flip the old task
remains visible. The next task can resume early to answer a configure.
Blanking and a session lock withdraw visibility immediately. A lost
keyboard focus alone does not make a visible card idle.

- **Foreground** is the active application in the displayed scene.
- **Visible** includes a live Overview card, a window entering the layout and
  the application in use while the shade or the drawer covers it.
- **Background** begins when a task is absent from both views.
- **Idle** means thirty continuous seconds in the background. Showing a
  card resets that interval. This is eligibility for resource reclaim,
  not a claim about how busy the process is.

[The Wayland adapter](../src/server/activity.rs) sets the
[xdg_toplevel suspended hint](https://wayland.app/protocols/xdg-shell#xdg_toplevel:enum:state)
for hidden roots and dialogs on protocol version 6 or newer. droidloom
[stops its applications by it](0024-android-windows.md#hidden-windows), so their
cards wake only when they are chosen. This advisory
configure adds no layout wait. Legacy clients retain normal frame callback
pacing. No process is paused.

The native [monitor](../src/monitor.rs) subscribes to kernel
[PSI triggers](https://docs.kernel.org/accounting/psi.html). The two-second
window uses 200 ms of partial memory stalls for high pressure and 100 ms
of full stalls for critical pressure. These are initial tuning values.
Each watch samples its own cumulative stall time before registration and
on priority notifications only. It forwards the signal if the corresponding
`total` counter also grew by at least the threshold since the previous
sample. The kernel remains responsible for the sliding time window.
A missing trigger is logged. There is no fallback polling loop.

On the Pixel 7 Pro with Linux 7.4, an independent unprivileged client got
`POLLPRI` for both watches 274 ms after registration while neither total
increased. The [kernel's initial window](https://github.com/okhsunrog/linux-cheetah/blob/3bef8f2d99615edcead42aa49f368c3515143a7c/kernel/sched/psi.c#L1382-L1400)
uses the polling aggregate, while unprivileged watches use the averages
aggregate for subsequent updates. Validating the counter also handles a
duplicate wakeup. A real first event can pass immediately.

1. After any pending display submission completes, discard only Slint
   texture targets absent from the published paint plan. A later cache
   miss rerasterizes the tile. The output transaction continues to own all
   live scanout buffers.
2. Under critical pressure consider only applications whose confirmed
   windows are all idle. The newest background transition starts the
   interval. A pending launch, a visible window in another process or an
   idle inhibitor protects the entire application. Only scopes with
   directly supervised roots qualify. Prefer a different candidate from
   the previous request, then the oldest eligible one.
3. A worker checks the dedicated cgroup's membership, the presence of the
   launcher child and the absence of other window processes. A change in
   topology or eligibility cancels work still queued. Once the kernel
   accepts a write it cannot be recalled.
4. Request up to 32 MiB of cold file cache with
   [memory.reclaim](https://docs.kernel.org/admin-guide/cgroup-v2.html)
   and `swappiness=0`. Skip scopes with less than 1 MiB of inactive file
   pages. Allow one request at a time and at most one per thirty seconds.
   Never write to an inherited cgroup, signal or kill an application,
   set a hard memory limit or clear the system's caches.

The NixOS module supplies the absolute `CHEETAH_SYSTEMD_RUN` path unless
`services.cheetah-shell.appScopes = false`. The first launch probes
[systemd-run --user --scope](https://www.freedesktop.org/software/systemd/man/latest/systemd-run.html)
with an inert command. If unavailable, programs launch directly. A real
application command is never blindly retried. Only a scope observed on
the launcher's own unreaped child with the exact generated unit name can
provide a control handle. Relative access through the open directory
preserves its identity across path reuse. No names come from Wayland.

The [session unit](../nixos/session.nix) stops `cheetah-session.target`
on exit. Each scope has [PartOf](https://www.freedesktop.org/software/systemd/man/latest/systemd.unit.html#PartOf=)
and `After` dependencies on that target. This makes a session stop clean
up its application groups, including helpers that never connected to
Wayland. Closing an application cannot stop the session. For nested
development the [winit adapter](../patches/smithay-winit-exit.patch)
also reports a lost host to the event loop, so an independent nested
shell can exit even when the host never requested a window close.
The nested output advertises the scheduler's 60 Hz fallback when the
host reports an unknown refresh rate. GTK 4.24.1 uses this value as the
divisor in its [frame callback](https://github.com/GNOME/gtk/blob/4.24.1/gdk/wayland/gdksurface-wayland.c#L288-L309).
Short-lived session helpers are [reaped on exit](../src/runtime/helpers.rs)
through pidfd readiness. They never appear in the launch history.

## What other compositors do

[GNOME Shell tracks window associations](https://github.com/GNOME/gnome-shell/blob/main/src/shell-window-tracker.c#L387-L469)
separately from [choosing an existing window to activate](https://github.com/GNOME/gnome-shell/blob/main/src/shell-app.c#L366-L416).
KWin [updates the desktop file name from a Wayland application ID](https://invent.kde.org/plasma/kwin/-/blob/1ffc9ecb3f31ad1a6a7aa8899c7459a3eaaaae24/src/xdgshellwindow.cpp#L848-857).
[Marathon](https://github.com/patrickjquinn/Marathon-Shell/blob/main/crates/marathon-shell-native/src/tasks.rs#L1-L10)
coordinates launch, window and lifecycle events in one task model.
Cheetah keeps the decision in the application registry and uses the last
completed foreground frame as its recency signal.

These implementations answer different questions. The time a window
leaves the display, the time the toolkit is told about it and the time a
process becomes eligible for resource management can all differ.

| Reference | Decision in the source | Consequence for Cheetah |
| --- | --- | --- |
| [Niri](https://github.com/niri-wm/niri/blob/87b894424e1e190517690de099542679a0eddb97/src/window/mapped.rs#L636-L700), [Mutter](https://github.com/GNOME/mutter/blob/main/src/core/window.c#L2298-L2347), [Phoc](https://gitlab.gnome.org/World/Phosh/phoc/-/blob/main/src/view.c#L629-660) | All defer suspension for a hidden window. Niri validates the mapping ID when the timer fires. Phoc cancels the timer on return. | Bind work to the mapping. A hidden window can resume immediately. Cheetah currently sends the advisory state at presentation and delays reclaim separately. The shade and the drawer do not hide the application in use. |
| [KWin](https://invent.kde.org/plasma/kwin/-/blob/1ffc9ecb3f31ad1a6a7aa8899c7459a3eaaaae24/src/scene/windowitem.cpp#L195-204), [COSMIC](https://github.com/pop-os/cosmic-comp/blob/5035d8af552ab11cf10c5366ef327a2f4256853c/src/shell/element/stack.rs#L1415-L1438) | KWin accounts for screen power and offscreen rendering. COSMIC chooses the active member inside each tab stack. | Compute visibility at the level that knows which content will be drawn. Two live cards can both be visible without keyboard focus. |
| [Sway](https://github.com/swaywm/sway/blob/master/sway/desktop/transaction.c#L840-L862), [Weston](https://gitlab.freedesktop.org/wayland/weston/-/blob/98bca6c281526815dc76e6b6dc1dce3c06ea14a5/libweston/compositor.c#L4459-4490) | Sway counts visible configure recipients when waiting for a transaction. Weston excludes occluded paint nodes from the per-output frame callback list. | Layout can wake an incoming window while the displayed snapshot still owns callbacks. The suspension hint alone starts no layout wait. |
| [Catacomb](https://git.sr.ht/~undeadleech/catacomb/tree/bc44730a2143f114ef5352363ca7ef5b8e78f8df/item/src/windows/mod.rs#L510-533) | The view selects which clients get frame callbacks. Overview requests background layers. | Cheetah renders live application previews, so the displayed card placements also participate. |
| [Marathon](https://github.com/patrickjquinn/Marathon-Shell/blob/main/crates/marathon-shell-native/src/tasks/lifecycle.rs#L678-L758) | Delayed freeze work checks a generation and eligibility again. | Revalidate a queued reclaim against the run and current window topology. Cheetah cannot infer that an arbitrary desktop process is safe to freeze from its windows alone. |

The [Smithay version filter](https://github.com/Smithay/smithay/blob/385347e83565e46de0379283e0e8209a4b6bcd55/src/wayland/shell/xdg/mod.rs#L954-L970)
and [wlroots wire encoding](https://gitlab.freedesktop.org/wlroots/wlroots/-/blob/faba98df61fc7b503d62045ee40f7b2d2e8b077d/types/xdg_shell/wlr_xdg_toplevel.c#L94-105)
handle protocol compatibility. The shell still decides which windows
qualify. The version check in the Cheetah adapter also avoids queuing a
configure for a change a legacy client cannot observe.

## Verification

- `cheetahctl inspect lifecycle` reports the standalone session's task
  states, desktop IDs, association origins, preferred windows, application
  activity and pressure counters. `cheetahctl pressure memory`
  exercises cache eviction there without applying host memory pressure.
  The counters describe logical texture sizes and kernel requests. Neither
  measures physical memory saved.
- [check-control](../scripts/check-control) advances the motion clock,
  checks idle and foreground transitions, verifies cache reuse and refill
  and disconnects the parent of an independent nested session.
- [check-pointer](../scripts/check-pointer) with the `lifecycle` argument
  uses private Sway, D-Bus and launcher fixtures. It terminates only its own
  example client, then tests a restart, dismissal, late map, reuse and close.
  The `slow`, `dbus`, `fallback`, `delegated`, `new-window` and `history` variants check
  handoff, menu actions, visit order and [recovery after restart](../scripts/application-fixtures.sh).
  Pass an absolute Chrome or Chromium path in `CHEETAH_TEST_BROWSER` for
  the optional `browser` test, or a GNOME Text Editor binary in
  `CHEETAH_TEST_EDITOR` for a real GTK client launched via D-Bus. Set
  `CHEETAH_TEST_SYSTEMD_RUN` to a real systemd-run path for the `scope` test.
  The host suite runs these variants when the variables are set.
- [Wayland fixtures](../src/server/fixture/frames.rs) cover rejected and
  completed frames, early resume and dialogs. Pure tests cover both exit
  event orders, stale credentials, cancellation and bounded history.

To test registration and one short-lived scope on a development machine
with user systemd and writable cgroup v2 memory controls, run inside the
development shell.

```sh
CHEETAH_TEST_SYSTEMD_RUN="$(command -v systemd-run)" \
  cargo test --locked --features phone --bin cheetah-shell -- --ignored --exact \
  lifecycle::scope::tests::one_disposable_child_in_a_private_scope \
  monitor::tests::psi_registration_can_sleep_without_polling
```

The ignored scope test requests one page of reclaim only after verifying
that the scope contains exactly its disposable child. It does not induce
system-wide memory pressure.
