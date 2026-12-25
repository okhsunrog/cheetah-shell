# Windows of Android applications

[droidloom](https://github.com/denialwm/droidloom) runs a whole Android beside the system and shows each of its tasks as an
ordinary Wayland window. One program of it, `droidloom-wayland`, has them all on one connection. The app ID of a window is
the Android package.

That works in the shell without a word about Android. This is what the shell does so that it also feels like one phone.

## How the shell knows them

By the name of the program that connects ([clients.rs](../src/server/clients.rs)). It gets no access that another client does
not have, so a program that takes the name wins nothing by it.

## Back

A swipe from the side is Android's Back key there, evdev's `KEY_BACK`. Other applications get Escape, or Alt+Left with
`CHEETAH_BACK_KEY`. Android's key map gives Escape no meaning: only a dialog that looks for it would close.

## The keyboard

A window of Android does not get smaller for the [on-screen keyboard](0023-keyboard.md). There a new size is a new configuration:
the field loses its focus, and Android closes the keyboard that has just opened. droidloom asks for the height that is covered
instead, with `denial_insets_manager_v1`, and Android handles it like that of a keyboard of its own.

The shell offers the third version, in which it says that none of its bars lies over a window. From a compositor with an older one
droidloom expects the bars of Denial and leaves 48 and 24 logical pixels free for them. With the protocol it also takes the
shell for Denial in one more way: it no longer reads its list of applications that go on while hidden.

## Launches and names

An icon runs `droidloomctl launch`, which ends as soon as Android has taken the request, and the window comes from a program
that was there before. So neither the process nor the start of the connection says that this is the window. Android does: it asks for
[activation](../src/server/activation.rs) of the window of each launch, without a press of the user to show for it. For any other
client that is a refusal. For Android it ends the launch that waits for a window of this package, and nothing else.

- **History.** The window belongs to that launch then, so the application has a card to reopen after a restart of the shell.
- **The tile waits while Android starts**, which takes half a minute after boot, and eight seconds more for the window.
- **A package with two icons** has the name of the icon that started the window, or of the first one if Android opened it by itself.
  A tap on either asks Android, unless there is a window from that icon. Android may well bring the window of the other one.
- **One connection** means nothing here: a window says nothing about its neighbours.

## Scale

A window has the scale from `fractional-scale-v1`. For things without a window, such as the pages of a browser, Android takes
the scale of the display from the size in `xdg-output`. Without that it would be 4 where a window has 3.5.

## Notifications

droidloom passes Android's notifications on as [ordinary ones](0027-notifications.md), with hints that say whether to make
a noise about it and whether the user may take it away. It hands the activation token of an answer to the window that Android
opens for it. Without one the window would stay behind the current one, because Android has no press of the user to show.

## Hidden windows

xdg-shell's `suspended` is more than a hint for droidloom: it stops the application, as if the user had left it, and starts it
again later. So the shell is careful with it ([activity.rs](../src/lifecycle/activity.rs)):

- The application in use goes on under the shade and the drawer. This is so for all applications.
- In Overview an Android application that has been left stays stopped until it is chosen. Its card shows the last picture.
- A window that waits to come to the front is not told that it is hidden before it gets there.
- The lock, the cover and a dark display stop everything.

## New applications

droidloom writes a desktop entry for each launcher icon of Android. The shell watches the
[directories of entries](0012-service-runtime.md), so an application that Android has installed is in All Apps a second later.

## The display goes dark

`zwlr_output_power_v1` tells a client whether the display is lit ([output_power.rs](../src/server/output_power.rs)). droidloom
puts Android to sleep with it. A client can only ask: a wish for another state gets the present one as the answer.
