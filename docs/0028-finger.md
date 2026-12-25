# A finger on the lock screen

With a [PIN](0022-pin.md) set and a finger known, the wake cover also opens to that finger. The cover shows a mark where the sensor
is, and there is nothing else to press.

The shell knows nothing about fingers. It asks a service of the system, which has the sensor and the rules. On the Pixel 7 Pro that
is `cheetah-finger`. There the sensor is under the panel and belongs to the secure part of the processor.

## The service

`services.cheetah-shell.fingerSocket` (`CHEETAH_FINGER_SOCKET`) is the path of a Unix stream socket. Without it there is no page
in Settings and the cover is as before. A connection is one request, a line of JSON, and its answers, a line each. **The sensor
looks for as long as the connection is open.**

    {"do":"look"}
        {"finger":"wait","at":[717,2360,121]}       it looks. The middle and the radius of the sensor, on the upright panel
        {"finger":"seen"}                           there is one
        {"finger":"again"}                          not enough of it to say anything
        {"finger":"no"}                             another one
        {"finger":"open"}                           the end: open the session
        {"finger":"pin","why":"tired"}              the end: only the PIN opens

    {"do":"status"}                                 {"ready":true,"fingers":[12]}
    {"do":"add","pin":"271828"}                     "wait" as above, {"left":38} after each touch, {"added":12}
    {"do":"forget","id":12,"pin":"271828"}          {"ok":true}

`why` is `restart` (no PIN yet since the start), `old` (three days ago), `tired` (too many other fingers), `broken` or `nobody`.
A wrong PIN gives `{"refused":true}`. A failure is `{"error":"..."}`.

The service must decide about the PIN and the misses itself. Any program of the user may connect. One that does can make the sensor
look, but the light and the finger stay on the glass, and its `open` opens nothing in the shell.

## What the shell promises

- **It looks only at a lit cover**, without the keys of the PIN, the power menu or a locker. The PIN's 8 lies on the sensor.
- **Only an answer to this look opens.** The display going dark ends the connection. An answer that crosses it opens nothing.
- **After `pin` the same cover does not ask again.** The next one does.
- **A finger opens the cover and nothing else**: no key, no file, no new PIN. To add or delete one, the PIN is typed first. The
  digits go from the keys to the service and are wiped.
- Too many tries and an old PIN are said on the cover. That a PIN comes first after a restart is what everybody expects.

A lit panel is needed, so the power key comes before the finger.

## In the code

[finger.rs](../src/finger.rs) has the conversation and what the cover shows. [Its tests](../src/finger/tests.rs) play the service.
[state.rs](../src/state.rs) says when a finger could open something (`looks_for_finger`), `update_finger` in
[events.rs](../src/runtime/events.rs) puts the two together and finds the sensor on a turned display (`panel::Glass`). The mark and
the page of a new finger are in [system.slint](../ui/system.slint).
