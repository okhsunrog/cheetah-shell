# Notifications

The shell owns `org.freedesktop.Notifications` on the session bus. [The inbox](../src/notifications.rs) keeps the last 64
entries in memory, decides which of them ask for attention and takes the user's answers.

## What asks for attention

A new notification does, unless its urgency is low. One that replaces another only if

- it became critical, or
- its words changed after ten seconds without a new version, and the user has not swiped the banner or the card away.

So the progress of a download shows its banner once and stays where it is in the list, and a chat that replaces one
notification for all its messages is heard again. An application may go on replacing one that the user has dismissed or
answered. It comes back under its old number, and the same rules decide whether it is heard.

A notification is replaced by the connection that sent it or by one with the same application name, as with `notify-send -r`.
Any program of the session can close one whose number it knows.

A sender can decide itself with `x-denial-alert`, a hint of [Denial](https://github.com/denialwm/denial). [droidloom](0024-android-windows.md)
gives it to each notification of Android, by the rules that the user has set there. It wins over the ones above and over a low
urgency, but not over do not disturb.

| Asked for attention | Display on | Cover or dark display | Do not disturb |
| --- | --- | --- | --- |
| Banner | yes, unless the shade is open | no | critical only |
| Sound and vibration | yes | yes | critical only |
| Light | | the cover for six seconds | critical only |

**Sound and vibration** come from feedbackd. [The bell](../src/notifications/bell.rs) calls `TriggerFeedback` with the
`desktop-entry` hint, or else the name of the application, and an event for the category:

| Category | Event |
| --- | --- |
| `email.*` | `message-new-email` |
| `call.incoming` | `phone-incoming-call` |
| `device.*`, `network.*`, `transfer.*`, `presence.*` | `notification-new-generic` |
| any other, or none | `message-new-instant` |

`suppress-sound` asks for feedbackd's profile `quiet`, which only vibrates. The theme and the user's profile decide the
rest. Messages within two seconds make one sound.

**The cover** of a dark display is lit for six seconds. A finger on it holds it. The power key keeps the display on, a swipe
asks for the PIN if there is one. After a glance the session is exactly as closed as before. The seconds in which one may [come back without
unlocking](0025-idle.md) go on during it. On the cover nothing of a notification can be tapped. Before that the shell asks the proximity sensor for half a second, so that a phone in a pocket
stays dark. Without an answer it lights up.

The cover names up to three applications with their numbers, never a sender or a text. Settings → Notifications has
switches for the light and for the names, which leave only the number. They are the files `notice-wake` and `notice-names`
in `$XDG_CONFIG_HOME/cheetah-shell`, with `0` for off. `quiet` is do not disturb.

## The list in the shade

A card shows the application's icon and name, the time (or the day), the title, two lines of the text and up to three
buttons. The mark in its corner shows the whole text. A picture comes from `image-data`, `image-path` or an icon that was
given as a file. The icon is that of the desktop entry, or the one the message names.

An application with three or more notifications shows the newest one and a line that opens the rest.

| Finger | Does |
| --- | --- |
| Up and down | Scrolls. Up from the end of the list closes the shade |
| Sideways on a card | Takes the card along. Past a third of its width, or thrown, it is dismissed |
| Tap on a card | The default action, or the application of the `desktop-entry` if there is none |
| Tap on a moving list | Stops it |

With the hint `x-denial-clearable` set to false only the sender takes a card away, as with a call: it comes back from a
swipe, Clear all leaves it, and it stays after an answer.

### Who comes to the front

Before `ActionInvoked` the shell sends `ActivationToken`. With it the application may bring its window to the front, for ten
seconds or until the user touches another one ([activation.rs](../src/server/activation.rs)). An application that ignores the
token stays where it is, as before.

### Motion without paint

Slint paints the cards into a [texture](0011-slint-textures.md) of their own, a strip that is up to 480 dp longer than what
one sees. [The list](../src/notifications/list.rs) knows the place of each card in it. It owns the scroll, the throw, the
swipe and the way cards close a gap, and gives each frame a sprite per card. A paint is needed only if a notification
changes, or if the scroll leaves the strip. Slint measures the texts, because only it knows the fonts.

The shade page says where the list is (`notices-x`, `notices-y`, `notices-width`). Something new above it, such as media
controls, only has to move that.

### What a tap means

A press is resolved against the frame on the display, down to the button, and keeps the notification's number and the
action's key until release. The inbox then compares revisions: every entry remembers the one that brought its title and its
actions. An older list does not know them, so the tap is dropped. Other words in the body do not matter, or one could not
cancel a download. Clear all leaves what came after the finger went down.

A new notification does not move what one is reading: with the list scrolled, cards above the view do not push it down.

## Checking

The tests of `src/notifications` need no bus, no Slint and no display. `list::tests` throws random drags, swipes and
changes at the list and checks that each frame only takes what the strip has.

In test mode `CHEETAH_NOTIFICATIONS=1` offers the service. Give the session a bus of its own first, or it competes with the
desktop's. `cheetahctl inspect scene` lists every part of the cards that can be tapped, `inspect textures` counts the paints
of `notices`.
