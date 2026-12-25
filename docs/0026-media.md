# Media player and its keys

Applications that play something offer it on the session bus under `org.mpris.MediaPlayer2.*`
([MPRIS](https://specifications.freedesktop.org/mpris-spec/latest/)): browsers, music players, and droidloom for each media
session of Android. The shell shows one of them on a card and gives it the media keys.

## Which one

The one that plays. If several do, the one that was started last. If none does, the one that played last, as long as it is
paused: a stopped player has nothing to go on with, so it has no card. playerctl's daemon repeats another player and does not
count.

## The card

It is between the tiles and the notifications of the shade, with the title, the artist, the application, the picture, the
buttons and a line. If the player can seek, a finger along the line goes to another place of the track, and so does a tap.
Lying down the card has one row. It stays in the column of the tiles if there is room, else it goes above the notifications.
[pages.slint](../ui/pages.slint) has that in one place, `media`, `below-tiles` and `list-top`.

The picture is `mpris:artUrl`, a `file:` or `data:` URL with a JPEG or PNG. The shell does not fetch pictures from the network:
for `https:` the card shows the icon of the application.

The wake cover has a smaller card with previous, play or pause, and next. They work without opening the cover, also with a
[PIN](0022-pin.md), and nothing else does. The title is shown, as on Android. The card goes away while the keys of the PIN are
on the screen.

## The keys

Play, pause, both in one, stop, next and previous go to the player and never to a window. They work with the display dark and
under a locker, and they do not wake the display. Bluetooth headsets send them through BlueZ, wired ones as `KEY_MEDIA`. Without a player
they do nothing.

## Work

Nothing is polled. A signal of a player leads to one question for all of its properties, so the parts of a change need not
be put together, and a hanging player only misses its own answer. While no card is on the screen only the start and the end of
playing are followed, which is what the choice needs. The position is read with the rest and then computed from the rate and the
time. The line moves once a second while something plays and the card is on the screen, and there is no timer otherwise.

## In the code

[media.rs](../src/media.rs) has the choice, the position and what the card shows, and `Place` for the card of the cover: Slint
paints it from the same numbers that find the finger, as with the PIN. [media/bus.rs](../src/media/bus.rs) follows the players,
[media/art.rs](../src/media/art.rs) reads pictures, both on the service thread. A touch only counts for what a completed frame has
shown, and for the player that was on it: `turn` changes with the player.

A nested shell leaves the players of its host alone. With `CHEETAH_MEDIA=1` it takes them:

```sh
dbus-run-session -- sh -c '
  cargo run --example test-player -- demo "A song" "Somebody" 200 &
  CHEETAH_MEDIA=1 cargo run --bin cheetah-shell -- --test-mode'
```

`cheetahctl key 164` is the play key then, and `cheetahctl inspect scene` tells where the buttons and the line are.
