# Wayland conformance

Run `scripts/check-wlcs "$TMPDIR/results"` in the development shell.
[WLCS](https://github.com/canonical/wlcs) loads the small
[integration module](../scripts/wlcs.c). Each case starts a fresh
`cheetah-shell --test-mode` and connects real Wayland clients to its desktop
socket. The test directory contains GoogleTest XML, full client output and
a separate server log. There is no test-only protocol implementation.

## Scope

The selection in [check-wlcs](../scripts/check-wlcs) covers output
advertisement, callbacks, XDG construction and sizing, decoration,
viewport and fractional scale. WLCS 1.8.1 assumes desktop-style placement
and activation in many other cases. Cheetah places windows in a deck.
The adapter opens Overview when a second client connects so frame tests
have two visible surfaces. The suite does not require the compositor to
send callbacks to hidden windows. It does not cover arbitrary desktop
window positioning, pointer warps or interactive desktop resize.

The stock 1.8.1 `XdgPopupStableManager` calls `wait_for_frame_to_render`
in its constructor. The parent attaches a buffer immediately after
`get_toplevel`, before a bufferless commit, configure and acknowledgement.
That fails the [XDG initial handshake](https://wayland.app/protocols/xdg-shell)
before the popup under test can exist. Keep that check strict. Run
`cargo test --locked --bin cheetah-shell server::fixture` for the
[popup tests](../src/server/fixture/popups.rs) with a configured parent,
real surface roles and controlled frame completion. The two suites
exercise different contracts.

## Pinned Smithay

[The local patch](../patches/smithay-xdg-lifecycle.patch) covers requests
handled inside Smithay before the server handlers run. Recheck it when
updating Smithay.

- Check surface role, existing content and acknowledgement before allowing
  XDG buffers. Reset configuration on a null-buffer unmap.
- Advertise WM capabilities on role creation. Wait for the bufferless
  initial commit before the first XDG configure. A zero-sized positioner
  anchor is valid, negative dimensions are invalid.
- Announce the initial decoration mode and report orphaned decorations.
  Duplicate viewport and fractional scale objects report errors through
  their respective manager objects.
- Register viewport validation even if a buffer was committed before
  viewport creation. Apply scale and transform on commits that reuse the
  previous buffer and check crop bounds in the resulting logical space.
- Rebuild opacity after an opaque-region-only commit. Clip both edges of
  a region crossing the surface boundary before using it for culling.

Ordinary mobile windows retain their tiled work-area size. Maximized
state follows the client's explicit request. Only maximize and fullscreen
are advertised. A remap requires a new configure handshake and receives
a fresh task ID.
