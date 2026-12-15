# Record and replay gestures

Start a virtual display with two live windows using `nix develop -c just test-mode`.
Run the following inside the same development shell environment in a
second terminal. Both sessions need the same private XDG_RUNTIME_DIR.

```sh
ctl="$(cargo metadata --no-deps --format-version 1 | jq -r .target_directory)/debug/cheetahctl"
"$ctl" pause
"$ctl" scene app
"$ctl" advance 1000ms
"$ctl" record start
"$ctl" touch down 0 720 3090
"$ctl" advance 60ms
"$ctl" touch move 0 720 1950
"$ctl" advance 150ms
"$ctl" touch up 0
"$ctl" advance 1000ms
"$ctl" record stop overview.json
"$ctl" replay overview.json
"$ctl" inspect gesture
```

The recording is a bounded JSON document with normalized points, motion
timestamps in microseconds, pointer and touch actions, rotation, scene
presets and navigation tuning. Replay validates the entire file before
dispatch, restores the initial detent, applies the recorded parameters
and advances a paused motion clock. It leaves the clock paused for
inspection. Use `resume` and `tune reset` to return to defaults.

To record with a mouse in the nested playground, run

```sh
target=$(cargo metadata --no-deps --format-version 1 | jq -r .target_directory)/debug
cargo build --locked --bin cheetah-shell --example frame-client
"$target/cheetah-shell" --playground --record-input gesture.json -- "$target/examples/frame-client" --pair
```

Capture starts on the first contact. Release the last finger and close
the window normally. The file must be new. Play it on a separate
`--test-mode` session with the same initial task count and order.
`scripts/check-pointer ARTIFACT_DIRECTORY playground` exercises this
route with a 400 × 800 nested display and the 1440 × 3120 test backend.

## Boundaries

- Record after settling. The trace contains the initial view and row,
  not a copy of the running applications, settings forms or pending frames.
  Keep the same fixtures, orientation and application state when comparing
  results. Use the same dimensions for pixel-perfect comparisons.
- No key values, typed text, application IDs, client buffers or screenshot
  paths are in the format. Coordinates can still reveal actions. Use test
  data and only replay files you trust on an isolated test display.
- Playback drives the real router. A tap can affect the attached client.
  There is no native recording or replay socket. Commands such as key
  injection, direct task operations and status simulation are outside
  the recording, as are client response time, Slint timers and GPU timing.
- A file holds at most 16,384 events, sixteen simultaneous touch slots and
  one hour of motion time. Invalid coordinates, inconsistent slots and
  decreasing timestamps are rejected. Stop after releasing all contacts.
