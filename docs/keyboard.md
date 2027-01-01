# Keyboard

Code: `src/keyboard.rs`, the `keyboard` worker in `src/workers.rs`. Linux only; remaps need KDE Plasma 6 on Wayland. [corsair-plan.md](corsair-plan.md) has the research on what a Corsair K70 speaks.

## Remaps are KDE settings

- A remap only switches on an XKB option (a ready-made key change) that xkeyboard-config ships. It goes in `[Layout] Options` of `~/.config/kxkbrc`, written by `kwriteconfig6 --notify`. That needs KDE Frameworks 6.11; older ones refuse and write nothing.
- Don't grab input devices, write own XKB files or need a root daemon. A hang or a broken file there means a keyboard that doesn't type. PR #75, which added the page, compares the ways.
- KWin reloads the file live: on `--notify` since Plasma 6.5, before that only on the D-Bus signal that `tell_kwin` sends. Tried on 6.8.4 and 6.3.6.
- The first change also sets `ResetOldOptions=true`. Without it KDE ignores its own list and uses the environment's `XKB_DEFAULT_OPTIONS`, so `options()` reads those then.
- The card is hidden while the only keyboard is a Keychron we can edit, because its own page does the same (`kde_keys_needed`). It always shows while one of the options is on, so undoing never depends on us recognizing a keyboard.
- KDE's tool drops comments, so the file from before the first change is kept as `~/.config/rig-hub/kxkbrc.before-rig-hub`.
- The test that writes and undoes runs KDE's real tools on a temp folder. It skips itself where they are missing, so also in CI.

## Adding a remap choice

- Letters, digits, Enter, Space, Shift and right Alt must never be part of one.
- Two options on one key can break it: `ctrl:lctrl_meta` plus the Alt/Windows swap loses left Ctrl. So `Key::changed_by` covers every shipped option that touches the key. A row with a foreign option is locked, and nothing here ever removes the foreign one.
- Compile the new choice for all layouts and next to every shipped option (`xkbcli compile-keymap`), as was done for the current ones.
- The option must exist in xkeyboard-config 2.41: KWin silently ignores names it doesn't know.

## Caps Lock guard

- KWin keeps Caps Lock on when the keys change. So while its light is on (`/sys/class/leds/*::capslock`) setting Caps Lock to a remap is refused; the user would be stuck in capitals. Switching it back to Normal is allowed.
- `grp_led:caps` makes that light show the layout instead, so it locks the Caps Lock row. Of the 233 shipped options only it and `caps:shiftlock` change what the light means.
- About 1 in 20 people has no keyboard with that light. Then a change is not refused, so the page says how to get out of capitals.

## Reset

- It goes by option names, not by who switched them on: every option in `KEYS` goes, also one the user picked in KDE's settings, and also on a locked row. So the way back never depends on a file of ours.
- Options that are not in `KEYS` stay.

## Which input device is a keyboard

- Mice, joysticks, laptop touchpads and YubiKeys list a full keyboard too. `keyboard::keyboard_node` decides by mouse/joystick buttons, lights, node order and name. The rule was tried on about 1100 device lists from the web, so don't simplify it.
- Behind a Logitech receiver only the name tells a mouse from a keyboard with a touchpad.
- A keyboard it misses only lacks its status line. Remaps work for all.

## Check by hand

Dev rig: Corsair K70 CORE RGB over USB.

- The real keyboard is listed with its link; the mouse and joystick are not. Unplug and replug shows "Not connected" and back. Battery of a wireless keyboard.
- A remap works live, on the lock screen and after a new login. The reset button works with the mouse alone. With Caps Lock on, setting Caps Lock to a remap is refused.
