# Cheetah Shell

A desktop experiment for the Pixel 7 Pro phone shell. The nested compositor displays a live Wayland client and a Slint gesture bar in one window.

## Try it

From a Linux Wayland desktop with graphics drivers installed, run:

```sh
nix develop -c just demo
```

Run `nix develop` from the repository root on a fresh checkout. It links the patched Slint source at `.deps/slint` for Cargo. The runtime, UI compiler and renderer come from the same upstream `master` revision pinned in `flake.lock`. To test a newer master, run `nix flake update slint`, enter the development shell again and run the desktop checks below. Refresh `Cargo.lock` with `cargo build` if dependencies changed.

Hold the left mouse button near the bottom edge and drag upwards. Stop partway and watch the moving stripe in the client. Release to settle at the nearer endpoint. Grab the lower edge of the card and drag it down to return. Closing the host window ends the session and its example client.

The example client runs as a separate process on the compositor's private Wayland socket. Its two-dimensional pattern makes movement and scaling visible. Its animated stripe advances only after a frame callback. The compositor prints its socket name for experiments with other SHM clients.

## Desktop checks

Pass a directory for each run. Each check starts its own display, stores screenshots and logs in the requested directory, and tears down its session on exit.

```sh
nix develop -c just check-desktop "$PWD/target/checks/weston"
nix develop -c just check-pointer "$PWD/target/checks/pointer"
nix develop -c cargo test --locked
nix develop -c cargo clippy --locked --all-targets -- -D warnings
```

- **Weston** runs the nested compositor with EGL on a virtual output. The check holds the gesture halfway, reads three composed frames, and verifies card geometry, client updates, the white bar, transparency and alpha blending.
- **Sway** runs the ordinary interactive binary on another virtual output. An external Wayland virtual pointer presses, drags and releases. The check samples host screenshots from `grim` until the window moves and settles back. This exercises the winit event path as well as presentation to the host.
- **Rust tests** cover the relationship between finger travel and card geometry, cancellation, input outside the gesture area and interrupting a settle animation.

## Source

- [scene.rs](src/scene.rs) composites the current client surface tree and the cached shell texture into a supplied GLES target.
- [shell_ui.rs](src/shell_ui.rs) owns the Slint platform adapter. [gesture-bar.slint](ui/gesture-bar.slint) contains the visual component.
- [gesture.rs](src/gesture.rs) maps normalized input to card scale. Mouse and touch share the same transitions.
- [server.rs](src/server.rs) owns the Wayland globals and tracks client commits.

The prototype draws one toplevel, fits its buffer to the host window and repaints the output on damage. The sample client uses SHM. App input, full popup handling, client fractional scale, DRM/KMS presentation and device latency measurements belong to subsequent experiments.
