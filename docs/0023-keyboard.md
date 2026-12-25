# The on-screen keyboard

[Squeekboard](https://gitlab.gnome.org/World/Phosh/squeekboard) draws the keys and types. The shell decides when it is on the
screen.

A text field with focus does not ask for the keyboard: applications focus one when they start. The keyboard opens

- when the user **taps in a window and a text field of that window answers** within a second. A scroll that begins on a field
  opens nothing. A tap into a field that already has the focus opens it again;
- in a **terminal** that was just started;
- by a **long press on the gesture handle**, in any application, also in one that never asks for text. The same press closes
  it. In All Apps it starts a search.

**Back** closes the keyboard first, and only the next Back goes to the application. It also goes when the field does.

Every window remembers whether its keyboard was up, so it is there again after the shade, a dialog or another application. This
is forgotten when the window closes.

An application that brings its own keys says so with `on_screen_input_provided`. GNOME Calculator does, and the keyboard opens there
only by request.

## How a tap finds its field

The protocol, [text-input-v3](https://wayland.app/protocols/text-input-unstable-v3), says which field has the focus and not why.
What clients do when a field is tapped that has the focus already:

| | |
| --- | --- |
| GTK 4, VTE, Qt 6 | ask for the keyboard, with the `show_input_panel` of the second version of the protocol |
| GTK 3, Firefox | enable text input again, but for any tap in the window, also one on a button |
| Chromium 158 | nothing |

So the keyboard waits 150 ms to see whether the field keeps the focus. For the silent ones a tap near the line of the
caret counts; its position is part of the protocol. Chromium does not tell it for an empty text area: then any tap does that
leaves the focus where it was.

Even a client that asks needs a tap: Qt Quick does so for every field that gets the focus.

The window of the tap and that of the field are compared, not their clients: one client shows the windows of all Android
applications. Android also has to hear when the user closes the keyboard, or it goes on believing that it is there and never asks
again. `denial_text_input_panel_v1`, from droidloom's own compositor, tells it.

## Squeekboard's side

Squeekboard gets every activation, so it knows the kind of the field and has its layout ready. Only its surface is left out of
the layout until it is wanted. It appears at once, and nothing depends on a message getting there in time.

Smithay has the first version of text-input-v3 and the input method protocol knows no more. The shell offers the second and keeps
what it adds to itself.

Without a field nobody activates it. Then the shell calls `SetVisible` of `sm.puri.OSK0`, and squeekboard sends key events
instead of text. The shell never calls it to hide the keyboard: squeekboard would stay hidden for the next tap in the same field.

The shell starts it with `GTK_THEME=Adwaita:dark`, for which it has a style. If it ends, the shell starts it again after 250 ms,
and waits longer each time it does not stay.

## In the code

[osk.rs](../src/osk.rs) is the decision, without a clock or a Wayland type of its own. [Its tests](../src/osk/tests.rs) are the
rules above. [server/keyboard.rs](../src/server/keyboard.rs) tells it about fields, focus and touches,
[layers.rs](../src/server/layers.rs) places the surface or not, [keyboard/panel.rs](../src/server/keyboard/panel.rs) tells clients
that it was closed, [input/keyboard.rs](../src/input/keyboard.rs) is the long press
and [runtime/keyboard.rs](../src/runtime/keyboard.rs) the process.

The journal says why the keyboard opened. `cheetahctl inspect focus` of a test session has `on_screen_keyboard`. With
`CHEETAH_TEST_OSK=/path/to/squeekboard` that session starts a real one:

    CHEETAH_TEST_OSK=$(command -v squeekboard) dbus-run-session target/debug/cheetah-shell --test-mode -- gnome-text-editor
