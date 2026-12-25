# Cheetah Shell

A Smithay compositor for the Pixel 7 Pro. The native session drives the DSI panel and libinput devices through libseat. The same Slint home screen, shade, status bar and live Wayland cards run inside a desktop window for development.

[Scene policy and ownership](docs/0020-scene-policy.md) maps each decision to its writer, the displayed frame and the checks a new layer needs.
[Application lifecycle](docs/0021-application-lifecycle.md) covers foreground and background windows, pressure handling and manual reopening.
[Android windows](docs/0024-android-windows.md) says what the shell does for the applications of droidloom.
[Fingerprints](docs/0028-finger.md) covers the finger on the lock screen and the service it needs.
[Media](docs/0026-media.md) covers the card of the player, the keys of a headset and screenshots.
[Architecture decision](docs/0005-shell-boundaries.md) — Smithay and the built-in Slint UI share one process. The compositor owns Overview, including card headers and menus. Blocking service calls run outside the frame loop.
[Compositor rework and acceptance](docs/0014-compositor-completion.md) tracks the integration checks and the separate on-device checklist.
[Architecture review](docs/0019-compositor-review.md) follows an interaction through the new code and ranks the remaining risks.

[Slint textures](docs/0011-slint-textures.md) describes the UI cache and `cheetahctl inspect textures`.
[Runtime](docs/0010-runtime.md) describes the event loop, scene preparation and frame submission.
[Service runtime](docs/0012-service-runtime.md) describes the Tokio thread, calloop wakeups and shared D-Bus connection.
[Layout transactions](docs/0009-layout-transactions.md) coordinate fullscreen, rotation and keyboard insets across client commits.
[Frame snapshots](docs/0006-frame-snapshots.md) describe how rendering and client input share geometry across display submissions.
[Gesture ownership](docs/0013-input-routing.md) describes press targets, touch routing and cancellation.
[Notifications](docs/0027-notifications.md) covers what rings, lights the cover and shows a banner, and the list in the shade.
[Frame inspection](docs/0018-frame-inspection.md) shows hit regions, surface trees and damage.
[Gesture replay](docs/0017-gesture-replay.md) records timed input from a test session or the nested playground.
[Wayland access](docs/0015-wayland-access.md) lists connection roles and how to configure trusted layer clients.
[Protocol checks](docs/0016-wayland-conformance.md) cover the WLCS subset and the controlled Wayland fixture.
[Frame scheduling](docs/0007-frame-scheduler.md) describes how damage, presentation and callback deadlines determine when to submit a frame.
[Output transactions](docs/0008-output-transactions.md) describe the Pixel atomic DRM path, buffer lifetime and DQE updates.
[Pixel output measurements](docs/pixel-output-bench.md) cover idle submissions, direct scanout, sleep transitions and an optical shadow test.

## Try it

From a Linux Wayland desktop with graphics drivers installed, run:

```sh
nix develop -c just home
```

Run `nix develop` from the repository root on a fresh checkout. It links the patched Slint and Smithay sources under `.deps` for Cargo. The Smithay winit patch forwards the host keyboard layout’s logical keys and text to the launcher. The runtime, UI compiler and renderer come from the same upstream `master` revision pinned in `flake.lock`. To test a newer master, run `nix flake update slint`, enter the development shell again and run the desktop checks below. Refresh `Cargo.lock` with `cargo build` if dependencies changed.

Home shows the clock, wallpaper and your shortcuts. Pull up on the workspace or drag the suggested apps row up from below the overview cards to open All Apps. Drag the drawer down or press Escape to return to the screen you opened it from. The shelf grip also toggles the drawer. An upward swipe starting in the bottom 34 logical pixels goes straight Home from the drawer or the shade, including when either was opened over recents. A tap or an interrupted swipe in the drawer leaves it open.

All Apps reads installed XDG desktop entries and follows changes in their directories. Tap an icon to launch it on the private Wayland display. Tap Search to filter by name, purpose and keywords in English and Russian using Squeekboard on the phone or the host keyboard on the desktop, or browse pages with a sideways swipe or the page arrows. Press and hold an icon, then release to pin or unpin it. The home row holds five shortcuts and remembers them across restarts. The separate suggestions row prioritizes apps launched in this session.

On a new launch the tile grows from its location into the work area. Its icon pulses until the first mapped window and fades into the live content. Tap to dismiss the waiting screen. If the wait times out, a later window stays in Overview. Tapping the icon again returns to the window or resumes waiting for the same running child.

If an application has several windows, tapping its icon returns to the one most recently shown in the foreground. Open the card menu and choose **New window** when the application offers that action. Each window has its own card. Closing one leaves the others in place.

If a shell-launched app exits unexpectedly, its last card can offer **Tap to reopen**. On the phone, recents can also show apps from the previous session. Tap a saved card to start the installed app again, or swipe it away to forget it. These cards contain no screenshot or document data. The app decides which of its documents or tabs to restore.

The native Chromium, Google Chrome and VS Code launchers use Wayland and keep separate persistent user data under `$XDG_DATA_HOME/cheetah-shell/profiles/<socket>/` (default base `~/.local/share`). This lets them run alongside a desktop instance.

Drag down from the status bar to open quick settings over an app, recents or home. On Home, drag down from anywhere. The tiles are Wi-Fi, Bluetooth, sound, do not disturb, auto-rotate, night light and the flashlight, which needs write access to the `:torch` LED. Release midway to settle, or flick to open or close. Swipe up, tap the bottom handle or press Escape to dismiss. The Wi-Fi tile controls NetworkManager over D-Bus. The sound tile toggles the default PipeWire sink through its PulseAudio-compatible API. Both report availability from the machine running the shell. The Bluetooth tile switches the adapter and names what is connected. The [notification list](#wake-screen-sound-and-notifications) shows messages and actions from the shell’s session bus.

Signs in the status bar: a bell for waiting notifications, do not disturb, and a key while a VPN is up (WireGuard, or a tun device that a program holds). At the other end are Wi-Fi with its strength, the battery with a bolt while a charger is connected (green while it charges), and the percent. An exclamation mark at the Wi-Fi sign means that NetworkManager found no way to the internet or a login page. It only looks if its [connectivity check](https://networkmanager.dev/docs/api/latest/NetworkManager.conf.html) has an address to ask. `cheetahctl status 12:00 80 plugged wifi2 offline vpn` shows any of them in test mode.

`nix develop -c just demo` opens two Wayland toplevels with distinct colours. Pull up from the bottom edge and release to enter recents. A fast upward flick from an app goes home. You can also pause during the lift and slide sideways with the same finger to browse cards. A horizontal drag on the bottom handle switches directly to an adjacent app. On Home, a swipe from the bottom edge opens recents and a swipe higher on the wallpaper opens All Apps.

In recents, swipe up from the bottom 34 logical pixels to go home, or start higher, between the cards and the navigation strip, to open All Apps. Tap a card to return to its window. Swipe a card upward to ask that window to close. A short drag springs back. The application handles the close request and can prompt to save changes. When recents is empty, tap the background to return home.

Tap the name on a card to open its menu. Pin or remove a launcher shortcut, choose whether the app extends under the gesture handle, or request that the window close. Pinning needs a matching desktop entry. The navigation inset applies to all windows with the same Wayland app ID. Tap outside the menu to dismiss it.

The clock, battery and Wi-Fi indicators use the machine running the shell. The camera in the preview uses the Pixel 7 Pro panel profile. Resize the window to landscape to preview clockwise rotation. The binary also accepts `--rotation 0|90|180|270` before the client command. Closing the host window ends the session and its example client. The compositor prints its private socket name for other Wayland clients. Clients can submit shared-memory buffers or DMA-BUFs importable by the compositor GPU. GTK applications can bind the seat data device, and the launcher opens Chromium on the nested display with a session-specific profile.

The deck centers each card in the space above suggestions. A cached, downsampled blur of the static wallpaper stays behind the live surface trees. On tall screens the shelf rises by 48 logical pixels in Overview. Its gauges show memory in use (total minus available) and occupied slots in active zram swap devices. The zram figure is logical swap usage. Physical storage for compressed pages already counts towards RAM usage.

On cheetah the haptic driver (CS40L26) clicks when an upward drag pauses with the finger still down, when a back gesture arms, when a held power key opens its menu, and when a held gesture handle calls the keyboard. The click is the waveform Android uses; a kernel without waveform effects gets a 7 ms buzz instead. It is off in feedbackd's `silent` profile, like the vibration of applications. Set `CHEETAH_NO_HAPTICS=1` in the session environment to disable it.

## Brightness and Settings

The shade and Display page share one brightness control. Drag it in the shade to see the underlying screen while adjusting the panel. Release to restore quick settings. With automatic brightness enabled the slider adjusts the ambient light curve. The backlight task submits panel writes through Tokio filesystem operations. The shell saves the final position on release.

The renderer samples a padded Slint Flickable in three bands. The header and navigation inset stay fixed. Scrolling moves the middle source rectangle until it reaches the cached margin. Slint continues to handle inertia, input and layout. See [touch tracking, release physics and frame timings](docs/slint-scroll.md). The brightness control uses three separate atlas slices so thumb motion needs no new Slint rasterization.

Set `CHEETAH_TRACE_FRAMES=1` for diagnostic logs of atlas rendering, GPU waits, scene submission and KMS presentation. `CHEETAH_UNCACHED_SCROLL=1` forces the full raster path for comparison. Reproduce the same list movement in both runs without screen recording. A touch timestamp is the latest input sample associated with a submitted frame. It excludes sensor scanning, skipped samples and the panel response.

## Pixel screen capture over SSH

From the x86-64 development machine with Nix and the Pixel connected, run

```sh
scripts/capture-pixel home.png
scripts/capture-pixel gestures.mp4 8
```

Set `CHEETAH_HOST=root@172.16.42.1` for USB networking. The default SSH destination is `root@cheetah.local`. The script builds a small ARM64 reader, runs it in a temporary private directory under /run and streams the encoded output back over SSH. The phone needs FFmpeg with libx264. No capture service is installed. The reader has privileged access to the primary plane, including sensitive contents. Only record intended screens.

PNG captures have the size of the panel mode in use, 1440×3120 or 1080×2340. MP4 samples the center pixel of each 3×3 block at a target of 30 frames/s, 480×1040 or 360×780, without audio, for 1–60 seconds. A resolution switch during a capture ends it with an error. A changed framebuffer ID during a copy causes a retry. The recorder reports elapsed time and retries. The encoded frame rate is fixed even if sampling falls behind. Use KMS presentation timings to measure frame pacing. Capture uses the native panel orientation, linear XR24/AR24 or XR30/AR30 and 8-bit RGB output before DQE. It cannot show panel processing or physical touch latency.

## Settings

Open Settings from All Apps or the gear in the shade. It has a single card in recents. The icon can be pinned like any other launcher entry. Swipe in from a side or use the back arrow to return to the previous section. On the desktop, Escape also goes back.

Wi-Fi lists nearby networks and saved connections through NetworkManager. Select a network and confirm to connect. New networks support open, WPA/WPA2 Personal and SAE connections. The page of the connected network has the phone's address and the link speed. A saved network can get a new password, which replaces the old one once the access point has taken it, and can be forgotten. Sound controls mute, the volume of the default output and the default output selection. Display controls automatic rotation and landscape status bar placement. Device details are read-only. [Bluetooth](docs/0025-bluetooth.md) connects, pairs, renames and forgets devices through BlueZ. It searches, and lets others find the phone, only while its page is open. A pairing that another device starts has to be accepted on that page and is refused otherwise. [Battery](docs/battery.md) shows live power and health data, selects a power profile and controls charging on Cheetah.

Wallpaper chooses the picture behind Home and the cover: one of four drawings, which need no file, or one of the 30 newest JPEG, PNG and WebP pictures in `~/Pictures` and the folders in it. A picture is decoded on a worker thread, cut to the page and darkened where text stands, more if it is bright. It goes into one texture of the size of the page, and no copy stays in memory. When the display is turned it is read again, with a drawing in its place until then. The choice is in `$XDG_CONFIG_HOME/cheetah-shell/wallpaper`, a number from 0 to 3 or a path. A file that cannot be read gives the first drawing.

Storage shows the disk as one bar: the system in `/nix/store`, the files of the home, Android's data if they may be read, the rest and what is free. Below it are the largest folders of the home. A thread of low priority counts the files when the page opens and the last count is older than an hour, and keeps the result in `$XDG_CACHE_HOME/cheetah-shell/storage.json`. The page deletes nothing.

Apps lists what the drawer has. An application can be opened and stopped, its notifications turned off, its icon left out of the drawer (the search still finds it) and its windows extended under the gesture bar. Stop ends the scope in which the shell has started the application, and otherwise the program behind its windows. Of an Android application it closes the windows, because one program shows all of them. A notification that is not wanted is refused when it arrives, by its desktop entry or, if it has none, by the name of the application. The lists are `muted-apps`, `hidden-apps` and `edge-to-edge` in `$XDG_CONFIG_HOME/cheetah-shell`, one ID in a line.

Keyboard sets the layouts of the on-screen keyboard and their order. They are the input sources of GNOME's settings (`org.gnome.desktop.input-sources`), which Squeekboard follows. Accessibility sets the size of the text in applications (`text-scaling-factor` of `org.gnome.desktop.interface`) and leads to the display scale and the color correction. Both pages use the `dconf` command.

The rotation tile and the Display page share a single preference. Turning
off auto-rotate locks the angle of the displayed frame. The choice
survives restarts in `$XDG_CONFIG_HOME/cheetah-shell/rotation-mode`
(default base `~/.config`). Its value is `auto`, `0`, `90`, `180` or
`270`. A missing file selects the accelerometer. The `auto` field of the
separate `display` file controls adaptive brightness. Explicit
`--rotation` and desktop window geometry retain their preview behavior.

Settings → System → Shell language switches between the system default, English and Russian. The selection applies immediately and persists in `$XDG_CONFIG_HOME/cheetah-shell/language` (default `~/.config/cheetah-shell/language`). It affects the shell and launcher names. Applications inherit the session environment.

On a phone with a second operating system, Settings → Other system restarts into it. `CHEETAH_OTHER_SYSTEM="UNIT NAME"` (NixOS: `services.cheetah-shell.otherSystem`) names the systemd service that switches and restarts, and what to call the other system. The shell starts that service and shows a refusal. Without the variable there is no such page.

The [Settings design](docs/0004-system-settings.md) covers task lifetime, service access and the Material library. Run `nix develop` to initialize the local Material library path for the Slint compiler.

## Gesture navigation area

Desktop apps get a 24 logical-pixel bottom inset by default. To let a window extend behind the gesture handle, put its exact Wayland app ID on a separate line in `$XDG_CONFIG_HOME/cheetah-shell/edge-to-edge` (default `~/.config/cheetah-shell/edge-to-edge`). For example, a file containing `firefox` enables edge-to-edge for Firefox. Blank lines and lines starting with `#` are ignored. The shell watches the directory with inotify and applies changes to open windows, including after an atomic file replacement. The compositor chooses the handle colour from the background beneath it. The status bar and camera keep their own safe area.

## Pixel renderer benchmarks

[Pixel 7 Pro measurements and reproduction commands](docs/pixel-render-bench.md) cover Smithay GLES and Vulkan composition, the five Slint drawer renderer configurations and the live shell. Use `cheetah-shell --fullscreen` for an interactive nested session on a physical display.

[Vulkan composition](docs/vulkan-composition.md) measures drawing techniques on the same GPU with [bench/vulkan](bench/vulkan) and compares other compositors' Vulkan renderers.

## Gesture playground

Run `nix develop -c just playground` on a desktop. The nested compositor starts
two sample windows. Drag with the left mouse button to emulate one touch
contact. The window title shows playback speed and the current lift, row,
drawer and shade positions. Lift travels from 0 (application) through 1
(overview) to 2 (home).

| Key | Action |
| --- | --- |
| F1 | Go home |
| F2 | Open the app drawer |
| F3 | Open quick settings |
| F4 | Center the first card in overview |
| F5 | Open the first task if available |
| F6 | Pause or resume navigation and sheet animations |
| F7 | Pause and advance by one 120 Hz interval |
| F8 | Switch between quarter speed and normal playback, resuming motion |
| F9 | Cycle through hit targets, surface bounds, damage and off |
| F10 | Cycle the gesture parameter shown in the title |
| F11 / F12 | Decrease or increase the selected parameter |

In standalone test mode, use `cheetahctl tune hold-ms 150`, `cheetahctl inspect gesture` and `cheetahctl tune reset`. See [arbitration and tuning](docs/0013-input-routing.md#competition-and-handoff).

Try F6, F3, then several F7 presses to inspect the top panel as it opens.
The motion clock affects gestures and settling. Client frames, Slint timers,
Wayland timestamps and output scheduling continue in real time. Direct
manipulation remains available while paused.

Use `--playground` after an optional `--rotation 90` and before `-- PROGRAM`
to inspect another client. This option only works on the nested backend.
The launcher can focus existing tasks or open built-in Settings. Service
commands, saving display preferences and launching additional programs from
the drawer are disabled. An explicitly supplied program runs normally.

## Standalone control and screenshots

The experimental test server runs the regular shell, Wayland clients and
GLES renderer on a surfaceless EGL output. It requires a working Mesa EGL
driver and a private `XDG_RUNTIME_DIR`. It can run without a desktop, input
devices or a DRM seat. Run the entire smoke test with

```sh
nix develop -c scripts/check-control "$PWD/target/checks/control"
```

For interactive use, run `nix develop -c just test-mode` and use a second
terminal in the same login session. To start on Home with no clients, run
`nix develop -c cargo build --locked --bins` followed by
`nix develop -c cargo run --locked -- --test-mode` instead.

```sh
ctl="$(cargo metadata --no-deps --format-version 1 | jq -r .target_directory)/debug/cheetahctl"
"$ctl" inspect
"$ctl" pause
"$ctl" touch down 0 720 3090
"$ctl" advance 60ms
"$ctl" touch move 0 720 1950
"$ctl" advance 150ms
"$ctl" touch up 0
"$ctl" advance 250ms
"$ctl" inspect scene
"$ctl" inspect surfaces
"$ctl" inspect hit 720 800
"$ctl" screenshot overview.png
"$ctl" timeline frames.html
"$ctl" scene settings
"$ctl" advance 1000ms
"$ctl" rotate 90
"$ctl" inspect focus
"$ctl" screenshot landscape.png
"$ctl" quit
```

Use `cheetahctl --help` for the full list. Touch slots 0 through 15 use
physical pixel coordinates in the current orientation. Each sample
includes a touch frame. Pointer commands exercise the mouse path. Scroll
targets an application under the pointer. Key codes are Linux evdev
numbers for a press/release pair sent to the Wayland keyboard focus.
`power press` and `power release` drive the power key on the animation
clock. After `pause` and a press, `advance 500ms` opens its menu.
`volume up` or `volume down` opens the slider without changing host audio.
`inspect scene` shows both sets of bounds, the Back indicator and
`direct_candidate`. The latter checks the scene only. A physical device
must also accept the buffer and plane configuration.
The scene shortcuts operate on the first task. Changing scenes or rotating
cancels the current input sequence.

`inspect lifecycle` shows task activity and memory counters. In test mode
`pressure memory` discards hidden shell textures and leaves applications
alone. A visible card or a window about to be displayed cannot be idle.

The virtual display starts at 1440 × 3120 upright and 3120 × 1440 in
landscape. `mode 1080x2340` draws for the smaller panel mode and
`mode 1440x3120` returns. The shell lays out again as after a resolution
switch on the phone, at three quarters of the output scale. No KMS mode is
involved. Rotation recomputes the layout in upright image coordinates. It
does not exercise the physical scanout transform. The animation clock starts
running. `advance` freezes it and steps by up to 60000 ms. As in the
playground, client rendering, system time and Slint timers remain live.

Commands are serialized. Input and scene changes wait for a submitted
frame. Inspection and screenshots read the existing state without requesting
a new frame. A client can still have outstanding configure requests.
Check the returned state when waiting for a client to map.
Use `inspect scene` for the displayed [shell geometry](docs/0006-frame-snapshots.md) in physical pixels, including task IDs and Overview controls.
The JSON includes the private display name in `wayland_display`.
Screenshot paths stay in the CLI. The server sends PNG data over the socket.

Only `--test-mode` creates `$XDG_RUNTIME_DIR/cheetah-test.sock` (0600).
Other processes with the same UID can control that test session. Use a
separate private runtime directory for each parallel test. Exit with
`cheetahctl quit` for socket cleanup. The server refuses to overwrite an
existing socket. Never run untrusted clients in the test session.

## Task identity and navigation

The [window manager](src/wm.rs) keeps the ordered tasks, handles activation
and resolves close requests. Settings is a built-in task. It stays at the
end of the deck while client windows come and go. The Slint header and its
menu carry the task ID. Only geometry and spring calculations use positions.

- A `WindowId` belongs to one mapping of an XDG toplevel. Unmapping and
  mapping it again starts a new lifetime. Dialogs share their root's card.
- A `TaskId` belongs to a card and survives changes to its position.
  Closing and reopening Settings yields a new ID. IDs are local to the
  running compositor. Two windows with the same app ID have distinct IDs.
- An `AppKey` identifies an immutable catalog entry across translation
  changes. Its desktop ID is the only part persisted in task history.
- A `RunId` belongs to one launch request. A D-Bus service or an existing
  browser can handle a request in a process that is already running. A saved card has its own task ID.
  Opening it produces a fresh live task only after the new window maps.
- The view is derived from the current navigation state. During motion
  there may be no interactive task. The seat still determines actual
  keyboard focus, including dialogs, popup grabs and session lock.

In test mode, list the tasks with `cheetahctl inspect tasks`. The response
contains `view`, the active task ID (or null) and the ordered `tasks` array.
Pass an entry's `id` to `cheetahctl activate ID` or `cheetahctl close ID`.
If the clock is paused, advance it to settle the transition. A successful
close request allows a Wayland client to prompt, defer or decline. Query
the list again to observe actual removal. A stale ID is rejected.

The NixOS module enables `services.cheetah-shell.restoreTasks` and
`services.cheetah-shell.appScopes` by default. History holds at most
twelve desktop IDs in `$XDG_STATE_HOME/cheetah-shell/tasks-v1.json`
(default base `~/.local/state`). The launcher starts no apps from this
file at login. Hidden windows receive an xdg-shell suspension hint where
supported. Under memory pressure the compositor releases unused textures
and can ask the kernel to reclaim cold file cache from an idle application
in its own user scope. See [the lifecycle policy](docs/0021-application-lifecycle.md).

## Input ownership and focus

[ShellState](src/state.rs) is the state passed to calloop. Its window manager
owns the task list and navigation. The [input router](src/input/router.rs)
tracks the current contact sequence, key presses and the queues for Slint
and Wayland. [Backend adapters](src/input/backend.rs) translate winit and
libinput events. [Input handling](src/input.rs) converts device coordinates
and interprets shell gestures. Hardware touch, nested touch and the test
socket all use the same path.

The first finger chooses a shell gesture or a Wayland sequence. Additional
client contacts retain the original seat grab. A second finger cancels the
one-finger Back candidate. A tap beside the navigation handle is deferred
until release to distinguish it from a swipe. A touch tap preserves its
slot, initial location and down/up times. Mouse clicks remain pointer events.

[Focus policy](src/focus.rs) chooses the keyboard recipient independently
of the active task. A shade or drawer can leave an application active while
withdrawing keyboard and clipboard focus. The policy blocks new application
keys from the start of opening until the panel finishes closing. Escape
dismisses the panel. IME events are accepted only while the built-in editor
owns focus. The Wayland server applies the plan and owns the protocol grabs.
Session lock has its own surface and focus path.

The [fixture](src/server/fixture.rs) observes keyboard enter, leave and key
events on the client side and exercises both outcomes of a bottom-edge
touch. Run it with `cargo test --locked --bin cheetah-shell server::fixture`.
The standalone test exposes the active application and keyboard recipient
in `cheetahctl inspect focus`.

## Behavioral tests

```sh
nix develop -c cargo test --locked --bin cheetah-shell server::fixture
PROPTEST_CASES=10000 nix develop -c cargo test --locked --bin cheetah-shell input::sequences
```

The [Wayland fixture](src/server/fixture.rs) drives the production server and
one client over a private socket pair. A single-pixel buffer and viewport
supply window geometry without EGL. Tests decide when to commit a surface,
reject a submission and confirm a frame. They inspect events at the client.
The fixture bypasses KMS, GPU imports, rendering and the main event loop.
One test changes the output between both panel modes and checks wl_output,
the fractional scale, the unchanged configure and the routed contact.

The [sequence generator](src/input/sequences.rs) exercises the touch router,
card and sheet motion, changing window counts and cancellation across
rotations. It checks contact ownership, valid indices and finite geometry
after each operation. Avoid snapshotting incidental animation constants or
unfinished UX choices. Keep a reduced failure as a regression case when
its expected behavior is understood.

## Desktop checks

Run the [host suite](scripts/check-host) from the checkout. The development
shell supplies the test tools including Squeekboard and WLCS.

```sh
nix develop -c just check-host "$PWD/target/checks/host"
```

The runner writes `summary.log`, per-stage logs, Wayland conformance XML,
screenshots, an input recording, `diagnostics/frames.html` for the static
probe and `playground/frames.html` for the gesture run. It exits at
the first failure and names the log. It checks both Rust feature sets,
runs the isolated D-Bus tests, drives all four orientations with and
without a reserved gesture area, and uses the headless and nested backends.
No native session or phone is required. The sync_file check uses a local
DRM render node when available. It cannot change a display mode. Missing
Squeekboard and render-node checks are listed as skipped.

Set `PROPTEST_CASES` to change the default 4096 generated cases per property
and `CHEETAH_CHECK_RESTARTS` to change the two restart checks. To run a
particular stage, use the commands below.

Pass a directory for each run. Each check starts its own display, stores screenshots and logs in the requested directory, and tears down its session on exit.

```sh
nix develop -c just check-desktop "$PWD/target/checks/weston"
nix develop -c scripts/check-desktop "$PWD/target/checks/landscape" 90
nix develop -c scripts/check-desktop "$PWD/target/checks/edge" 0 edge
nix develop -c just check-pointer "$PWD/target/checks/pointer"
nix develop -c cargo test --locked
nix develop -c cargo clippy --locked --all-targets -- -D warnings
```

- **Weston** runs the nested compositor with EGL on a virtual output. The check holds the gesture halfway, reads three composed frames, and verifies card geometry, client updates, the handle, the camera, the two status groups and alpha blending.
- **Sway** runs the ordinary interactive binary on another virtual output. An external Wayland virtual pointer presses, drags and releases. The check samples host screenshots from `grim` to verify hold-to-overview, the neighbouring live surface, horizontal scrolling, tap-to-open and bottom-bar switching. It also drags the shade, operates both quick settings using private test providers, opens the app drawer from Home and Overview, searches with `wtype`, launches a real Wayland client and verifies that a pinned shortcut survives a restart.
- **Rust tests** cover the relationship between finger travel and card geometry, cancellation, input outside the gesture area and interrupting a settle animation.

## Package checks

The [package check](scripts/check-package) uses installed binaries from
the Nix store. It checks the three ELF targets, opens the test display,
switches from Home to Settings, checks input routing and rotates the
output. It saves PNGs and a frame report. It never starts the power
daemon. Run from the repository root in the development shell.

```sh
native=$(nix build --option builders "" --no-link --print-out-paths .#default)
scripts/check-package "$native" "$PWD/target/checks/installed"
```

On an x86-64 Linux host with `qemu-aarch64` in PATH, the optional
third argument selects ARM64 user-mode emulation with llvmpipe. Use
the same checkout for the package and graphics library paths. The
pinned ARM64 Mesa package can be obtained from the binary cache.

```sh
arm=$(nix build --option builders "" --no-link --print-out-paths .#phone)
mesa=$(nix build --option builders "" --max-jobs 0 --no-link --print-out-paths --impure \
  --expr '(builtins.getFlake (toString ./.)).inputs.nixpkgs.legacyPackages.aarch64-linux.mesa')
scripts/check-package "$arm" "$PWD/target/checks/arm64" "$mesa"
```

Software rendering under emulation can take minutes. Use these results
to check the target ABI and rendered output. Native GPU timing, scanout,
display power, sensors and real authentication require the device.

## Source

- [snapshot.rs](src/snapshot.rs) records geometry and visible surface commits for one frame.
- [scene.rs](src/scene.rs) builds ordered paint commands and selects texture samples.
- [render.rs](src/render.rs) executes those commands on a supplied GLES target, [vulkan](src/vulkan.rs) on the phone.
- [session.rs](src/session.rs) coordinates shell input, actions and service results.
- [shell_ui.rs](src/shell_ui.rs) owns the Slint platform adapter. [gesture-bar.slint](ui/gesture-bar.slint) composes the chrome and the [home and shade pages](ui/pages.slint).
- [gesture.rs](src/gesture.rs) maps normalized input to card scale. Mouse and touch share the same transitions.
- [server.rs](src/server.rs) owns the Wayland globals and tracks client commits.

The nested output advertises its scale through wl_output and fractional-scale-v1. Windows with a minimum size wider than the phone receive a larger logical work area with the same aspect ratio and a corresponding surface scale. Window placement and hit testing use the xdg window geometry.

App content receives native Wayland touch and keyboard events. A desktop mouse uses the same shell gestures. The shell starts Squeekboard on its own socket for text-input-v3 clients. It opens [when a text field is tapped](docs/0023-keyboard.md), with the button at the right end of the bottom strip, or by a long press on the gesture handle in any app. Swipe inward from either edge for Back. Release when the arrow lights up and the phone ticks, or drag back to the edge to cancel. With the keyboard up, Back closes that first. The default key is Escape. Set `CHEETAH_BACK_KEY=Alt+Left` for browser-style navigation. [Android applications](docs/0024-android-windows.md) get Android's own Back key. A short Power press only toggles the display, on release. Hold the key for half a second to open the centered power menu with Sleep, Restart and Power off. Tap outside the menu, press Escape or press Power again to leave it. Held for about five seconds in the NixOS configuration, the key switches the phone off through logind, menu or not. On the phone, Sleep requests suspend through logind after the panel turns off. Disconnect USB and lift the phone off the pad first. Wireless detection can remain enabled. Restart and Power off go to logind as well, once, and their row shows the progress or a refusal. A nested shell shows the menu and closes it without acting on its host. With the panel off or a session locker on screen, the key acts on the press and opens no menu. The volume buttons change the default sink.

## Native phone session

Build `packages.aarch64-linux.default` on ARM. On an x86-64 laptop, `nix build .#phone` cross-compiles against the same AArch64 graphics and input libraries and produces a package for the Pixel. Native build scripts and the Rust compiler run on the laptop. For deployment a NixOS configuration can select this package through `services.cheetah-shell.package`.

Import `nixosModules.default` and configure the local seat user:

```nix
services.cheetah-shell = {
  enable = true;
  user = "okhsunrog";
  startAtBoot = true;
};
```

With Phosh also installed, `systemctl start phosh.service` switches to Phosh. Start `cheetah-shell.service` to return. Switching compositor sessions closes their Wayland connections. The native backend selects the connected DSI panel of the card behind `/dev/dri/by-path/platform-1c240000.display-controller-card`; `CHEETAH_DRM_DEVICE` overrides the path. Run `cargo run --features phone -- --drm` from an available seat for development.

A maximized window reserves the status bar and navigation inset. An explicitly fullscreen client can use the entire panel. With an opaque linear DMA-BUF of exactly the current mode size, the upright phone can put the client directly on the primary KMS plane. Showing the shade, recents, a dialog or a keyboard restores GPU composition. To exercise that route, build the `frame-client` example with the `phone` feature and pass `--scanout` to it. It allocates for the mode announced by wl_output and again after a resolution switch. Native KMS flip completion supplies presentation feedback.

Slint exposes the shell's controls and actions on the user's AT-SPI bus when accessibility is enabled. The optional [native locker](docs/0015-wayland-access.md#optional-session-lock) uses a private ext-session-lock connection. If it exits while locked, protected output remains in force while the shell starts a replacement. The first-party theme and motion primitives live in [cheetah-look](look).

In landscape the status bar occupies the camera inset. Tap it to open quick settings, or pull down from the top edge. An inward swipe from the bar sends Back to the active app. The landscape panel button in quick settings switches between the camera edge and the top. Its selection is saved in the user configuration under `cheetah-shell/landscape-status-bar`.

## Pixel display policy

Settings → Display controls the panel backlight, ambient light, colors,
Night Light, resolution and refresh rate. Preferences live in
`$XDG_CONFIG_HOME/cheetah-shell/display` (defaults to `~/.config`).
Adaptive refresh selects 120 Hz on activity. Two seconds after it a video of
at most 60 frames per second gets 60 Hz, and so does a still picture, unless
the driver lets the panel lower its own rate. Then the 120 Hz mode stays,
which costs less at rest. See [cadence.rs](src/cadence.rs).
The 10-bit preference takes effect at login, falls back to 8-bit and leaves
the link at 8 bits per component. HDR brightness preferences are saved for
a future HDR path. All current composition is SDR.

Install the matching gs-decon module with dqe=3. Place this panel's exports
from cheetah-color in /var/lib/cheetah-color/{natural,adaptive}.bin with
read access for the session. Missing or invalid profiles fall back to
native panel color. The shell sets the CRTC LUTs for the entire output,
including direct scanout. Custom starts from Natural. Temperature and
contrast are relative matrix adjustments, without instrument calibration.
Night Light operates on local hours, with equal start and end disabling
the interval.

Settings → Display → Size and motion lists the sizes among the DSI
connector's modes. gs-decon adds 1080 × 2340 to the native 1440 × 3120
when it has verified at boot that it can switch. The panel scales the
smaller picture to its full size. A connector with one size shows it
read-only. Selecting a size changes the panel mode for the shell and all
clients in one atomic commit with the CRTC on. The scanout buffers, the
shell UI, wl_output, xdg-output and the preferred fractional scale follow. The output
scale is the display scale times mode width / 1440. The default 3.5
becomes 2.625 at 1080 × 2340, so sizes in logical pixels stay the same.
The refresh policy chooses among the rates of the selected size. If the
switch cannot be applied the panel keeps its mode, the preference returns
to it and the log has the cause. The same happens when the kernel reports
through the connector's link-status that the panel failed a switch it
had accepted. The commit that returns to the previous size sets
link-status back to GOOD. See the
[transaction notes](docs/0008-output-transactions.md#resolution). The
switch has unit and fixture tests, and the standalone test output draws
both sizes. The KMS path has not yet run on the panel.

The display file stores the choice as `width` and `height` once the
kernel has completed the switch. Without them the largest size applies.
At startup a saved size applies if the connector offers it. If it is not
offered the panel runs at full resolution and the file stays as it is. If
it is offered and refused, full resolution replaces it in the file. Files
from earlier versions may contain `reduced`. That key only asked
applications for smaller buffers on the same panel mode. It is ignored and
disappears at the next save.

Brightness uses the panel sysfs interface. While the display is lit, auto mode claims Light on
SensorProxy and falls back to the slider if lux is unavailable. The optional
sunlight boost requires the matching S6E3HC4 driver, ambient light of at
least 5725 lux and kernel temperature/time checks. Do not grant the shell
access to fingerprint illumination.

Without a touch the display dims and goes dark after a minute.
Settings → Display → Screen timeout changes that. Sleep when idle, below
it, is off by default: a sleeping phone gets no messages. See
[when nobody is there](docs/0025-idle.md).

## Wake screen, sound and notifications

**Settings → Security → Swipe to unlock** controls the built-in cover
at startup and on wake. The native session enables it by default. Turn
it off to start on Home and resume the current app or Home on wake.
The change applies to the next Power cycle without restarting the shell.
Anyone who wakes the device can immediately see and use the session.

The shell stores the preference in
`$XDG_CONFIG_HOME/cheetah-shell/wake-screen` (normally
`~/.config/cheetah-shell/wake-screen`). Use `0` to skip the cover and `1`
to show it. Manual file edits take effect at the next shell start.
Nested sessions default to off. Set `CHEETAH_COVER=1` to force the
startup cover in a nested test.

Swipe up at least 68 logical pixels to dismiss the cover. It consumes
contacts, drops client focus, disables direct scanout and shows the
number of notifications for each application without message contents. On its own it does not
authenticate the user. **Settings → Security → PIN** makes it ask for six
digits, if the system has a [service that checks them](docs/0022-pin.md). The independent ext-session-lock path continues to require
an unlock from the protocol owner regardless of this preference.

Volume keys change the default output by five percentage points. Hold to
repeat, drag the right-hand slider, or tap its speaker icon to mute. The
panel times out three seconds after the last operation. Volume down together
with Power saves a [screenshot](docs/0026-media.md#screenshots) in
`Pictures/Screenshots` instead. It remains
interactive beside the power menu. Showing or hiding it leaves the menu
buttons in place. Power actions still take a single tap.

The player that plays, or played last, has a card under the tiles of the
shade and on the cover, and it gets the media keys of a headset, also in the
dark. The [media notes](docs/0026-media.md) say which player that is and what
works at a cover with a PIN.

The shell owns `org.freedesktop.Notifications` on the session bus in DRM
mode. Pull a banner down to see the list. Swipe it sideways to dismiss it
or up to hide just the banner. It then stays away when the application
replaces the notification, unless that becomes critical. The progress of a
download does not hold its banner either: a new version is news after ten
seconds without one. Tap it for the default action, or for the application
if it has none.

The list in the shade scrolls. Swipe a card sideways to dismiss it, tap the
mark in its corner for the whole text. An application with three or more
notifications shows the newest one and a line that opens the rest. From the
end of the list a swipe up closes the shade.

A new notification rings and vibrates through feedbackd and lights the
cover of a dark display for six seconds, unless the proximity sensor says
that the phone is in a pocket. The cover shows which applications have how
many, never a text, and nothing on it can be tapped. Do not disturb, in the
shade or in Settings → Notifications, leaves only critical ones. Low urgency
messages only wait in the list. The last 64 entries live in memory until
dismissal, explicit expiry, eviction or session exit. Transient messages
skip the list. Inline replies are not implemented. See
[Notifications](docs/0027-notifications.md) for the rules, the hints and
how the list moves.

Use `nix develop -c env LIBGL_ALWAYS_SOFTWARE=1 scripts/check-pointer
"$PWD/target/system-check" system` for the private nested test. It starts
its own bus and enables the cover and notification service only in the
test shell. Ordinary nested sessions leave desktop notifications alone.

## License

Cheetah Shell is free software under the GNU General Public License, version 3 or later. See [LICENSE](LICENSE). The Material icons in `ui/icons/material` keep their Apache 2.0 license, included in that directory.
