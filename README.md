# Cheetah Shell

A desktop experiment for the Pixel 7 Pro phone shell. The nested compositor displays live Wayland windows, a Slint home screen, pull-down shade, status bar and gesture handle in one window.

## Try it

From a Linux Wayland desktop with graphics drivers installed, run:

```sh
nix develop -c just home
```

Run `nix develop` from the repository root on a fresh checkout. It links the patched Slint and Smithay sources under `.deps` for Cargo. The Smithay winit patch forwards the host keyboard layout’s logical keys and text to the launcher. The runtime, UI compiler and renderer come from the same upstream `master` revision pinned in `flake.lock`. To test a newer master, run `nix flake update slint`, enter the development shell again and run the desktop checks below. Refresh `Cargo.lock` with `cargo build` if dependencies changed.

Home shows the clock, wallpaper and your shortcuts. Pull up on the workspace or drag the suggested apps row up from below the overview cards to open All Apps. Drag the drawer down or press Escape to return to the screen you opened it from. The shelf grip also toggles the drawer.

All Apps reads installed XDG desktop entries. Tap an icon to launch it on the private Wayland display. Search by name with the host keyboard, or browse pages with a sideways swipe or the page arrows. Press and hold an icon, then release to pin or unpin it. The home row holds five shortcuts and remembers them across restarts. The separate suggestions row prioritizes apps launched in this session.

The native Google Chrome and VS Code launchers use Wayland and keep separate persistent user data under `$XDG_DATA_HOME/cheetah-shell/profiles/<socket>/` (default base `~/.local/share`). This lets them run alongside a desktop instance.

Drag down from the status bar to open quick settings over an app, recents or home. Release midway to settle, or flick to open or close. Swipe up, tap the bottom handle or press Escape to dismiss. The Wi-Fi tile controls NetworkManager via `nmcli`. The sound tile toggles the default PipeWire sink via `wpctl`. Both report availability from the machine running the shell. The notification area is a placeholder for this phase.

`nix develop -c just demo` opens two Wayland toplevels with distinct colours. Drag up from the bottom and pause for 220 ms to enter recents. Drag sideways across the cards, catch a moving row with a new press, then tap a card to open it. Swipe a card upward in recents to request that window close. A short drag springs back. The application handles the close request and can prompt to save changes. A horizontal drag on the bottom handle switches directly to an adjacent app. A quick upward release goes home. Drag up from its handle to return to recents.

The clock, battery and Wi-Fi indicators use the machine running the shell. The camera in the preview uses the Pixel 7 Pro panel profile. Resize the window to landscape to preview clockwise rotation. The binary also accepts `--rotation 0|90|180|270` before the client command. Closing the host window ends the session and its example client. The compositor prints its private socket name for other Wayland clients. Clients can submit shared-memory buffers or DMA-BUFs importable by the compositor GPU. GTK applications can bind the seat data device, and the launcher opens Chromium on the nested display with a session-specific profile.

## Gesture navigation area

Desktop apps get a 24 logical-pixel bottom inset by default. To let a window extend behind the gesture handle, put its exact Wayland app ID on a separate line in `$XDG_CONFIG_HOME/cheetah-shell/edge-to-edge` (default `~/.config/cheetah-shell/edge-to-edge`). For example, a file containing `firefox` enables edge-to-edge for Firefox. Blank lines and lines starting with `#` are ignored. Changes apply to open windows within five seconds. The compositor chooses the handle colour from the background beneath it. The status bar and camera keep their own safe area.

## Pixel renderer benchmarks

[Pixel 7 Pro measurements and reproduction commands](docs/pixel-render-bench.md) cover Smithay GLES and Vulkan composition, the five Slint drawer renderer configurations and the live shell. Use `cheetah-shell --fullscreen` for an interactive nested session on a physical display.

## Desktop checks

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

## Source

- [scene.rs](src/scene.rs) composites the current client surface tree and the cached shell texture into a supplied GLES target.
- [shell_ui.rs](src/shell_ui.rs) owns the Slint platform adapter. [gesture-bar.slint](ui/gesture-bar.slint) composes the chrome and the [home and shade pages](ui/pages.slint).
- [gesture.rs](src/gesture.rs) maps normalized input to card scale. Mouse and touch share the same transitions.
- [server.rs](src/server.rs) owns the Wayland globals and tracks client commits.

The nested output advertises its scale through wl_output and fractional-scale-v1. Windows with a minimum size wider than the phone receive a larger logical work area with the same aspect ratio and a corresponding surface scale. Window placement and hit testing use the xdg window geometry.

The prototype fits client buffers to the panel work area and grants frame callbacks to visible cards. [Panel geometry and gesture behaviour](docs/0002-app-deck-and-panel.md) describe the source measurements and desktop test assumptions. The sample client uses SHM. The active app receives mouse motion and left-button presses, releases and drags via `wl_pointer`. A single touch in app content drives the same pointer. Keyboard input for clients, native multi-touch, full popup handling, DRM/KMS presentation and device latency measurements belong to subsequent experiments.
