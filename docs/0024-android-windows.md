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
