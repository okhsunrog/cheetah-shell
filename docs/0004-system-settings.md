# System settings as an in-process task

The Settings icon and the gear in the shade open one Slint task. It uses
the shell's Slint renderer (Skia on Vulkan on the phone, a second EGL context
elsewhere) and shares its theme, input method and accessibility bridge. Closing the shade reveals the current
task. Opening Settings from the shade activates the Settings card. The
shade can also be pulled down over that card.

The [Pixel experiment](pixel-render-bench.md#settings-page-inside-the-shell-and-in-a-wayland-client)
measured a cached quick-settings page and the same page in a new Slint
client. The median time to visible controls was 136 ms and 541 ms respectively.
A mapped client came back in 192 ms. Those figures include the transitions
used in that experiment. The full Settings task allocates its page lazily
and incurs an atlas resize on first open.

## Task lifetime

The deck puts Settings immediately after the Wayland roots. When the
root list changes, its old and new indices participate in the anchor
calculation so the active card stays in place. The compositor crops the
Settings page from the same texture atlas as the drawer and shade. It
can scale and dismiss this card without repainting the page for each
gesture sample. Home preserves the section. Back from the password form
returns to Wi-Fi, Back from a section returns to the list and Back from
the list goes home. Swiping the card away releases its atlas allocation.
The lock transition resets the page and clears the password.

A separate Wayland client provides independent restart and crash isolation.
In-process UI shares the compositor's failure domain. Blocking service
requests run in worker threads and the compositor consumes their results
without waiting. The Wi-Fi list and connection worker runs independently
of volume changes. NetworkManager handles credentials and activation.
New profiles start volatile and are saved after activation. Saved networks
use the profile object path. The password field suppresses surrounding
text and sets the password purpose on the shell's text-input-v3 connection.
[NetworkManager activation](https://networkmanager.dev/docs/api/latest/gdbus-org.freedesktop.NetworkManager.html)

## Battery

The [Battery task](battery.md) shares this navigation stack. Back from
Port and cable returns to USB Power Delivery. Back from a battery subsection
returns to Battery, then to the main list. The [controller](../src/battery.rs)
issues a system bus request in a worker. It suspends periodic refresh while
the task is hidden or the display is off. Keep raw measurements and settings
keys independent of the selected language. Slint selects translated labels
and the presentation model formats units and decimal separators.

## Output selection

The sound worker uses the Pulse API exposed by PipeWire. It lists both
playback devices and the input nodes of automatic processing chains.
WirePlumber owns routing. The picker omits a smart filter unless it
explicitly allows direct targeting. In particular, the speaker loudness
chain in the phone audio package processes the built-in speakers. It
provides no second physical endpoint and requires no user selection.
Ordinary virtual outputs remain available. Choosing a device sets the
default output. Applications with a pinned route can keep it.

## Languages

The English strings in `@tr` are the source language. Slint embeds the
Russian PO file at build time. Rust workers return typed results. The
Slint bindings choose the translated message, including network state
and errors. Language changes keep the application indices stable and
rebuild the sorted view, shortcuts and card labels. Network names, external device names and third-party window titles
are supplied by their owners. The platform speaker profile gets a
translated name.

Use the bundled Slint version's extractor and GNU gettext to update the catalog.

```sh
slint-tr-extractor --no-default-translation-context -o "$TMPDIR/cheetah-shell.pot" ui/*.slint
msgmerge --update --backup=none translations/ru/LC_MESSAGES/cheetah-shell.po "$TMPDIR/cheetah-shell.pot"
msgfmt --check --statistics -o /dev/null translations/ru/LC_MESSAGES/cheetah-shell.po
```

## Material components

The Nix build takes Material from the pinned Slint checkout. The settings
list uses custom rows, with Material switches, a slider and action buttons.
The slider patch adapts the minimum, fractional step, thumb sizing and
keyboard and accessibility release fixes from km003c-slint and also tracks
drags begun on the track. The shell's system navigation and card transforms
stay in the compositor. The icons under ui/icons/material come from
[Google Material Icons](https://github.com/google/material-design-icons)
under the included Apache 2.0 license.
