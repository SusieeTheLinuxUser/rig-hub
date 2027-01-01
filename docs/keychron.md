# Keychron keyboards

Code: `src/via.rs` (protocol), `src/keycodes.rs` (key codes ↔ names), `src/keychron.rs` (the card on the Keyboard page), the `keychron` worker in `src/workers.rs`. Linux only, over the cable. Supported: V6 Max ANSI with knob (3434:0960).

It speaks VIA, the protocol Keychron's own launcher uses: 32-byte questions on a raw HID channel (usage page 0xFF60) next to the typing one. Keys, lights and macros live in the keyboard. Nothing sits between the keyboard and the system, so a hang here can't stop it from typing. Source for every command and limit: Keychron's firmware, github.com/Keychron/qmk_firmware.

## Editing

- `Live::cfg` is the draft, `Live::saved` is what the keyboard keeps. Only Save writes, except that lights are previewed live and go back on "Throw away".
- After a failed write the worker reads the keyboard again and the edits stay (`keep_edits`).
- "Are you sure?" comes when a code that `keycodes::lost` knows (Esc, Enter, Shift, letters, …) is on no key any more, per position of the Mac/Windows switch.
- The first read stores everything in `~/.config/rig-hub/keychron-0960-before.json`. Without that file there is no editing: it is the only way back to what the user had.
- A settings file may come from a stranger: a macro that can't be shown is refused, and the toast names the new ones. Our own backup skips dangerous keys and restores the rest.
- Key test pauses and a recording ends when another window gets the focus (even between two frames), so a password typed there can't land in a macro.
- The page asks for the Mac/Windows switch every 2 s while it is open.
- The factory reset (command 0x06) is immediate. Macros and lights stay.

## Never

- Never send 0x0A, 0x0B, 0xAA or 0xAB: firmware update mode, erase, factory commands.
- Never write a code `keycodes::dangerous` names, not even from an imported file: pressing it starts the update mode or wipes the keyboard.
- No firmware updates: one that breaks off can leave the keyboard dead. See below.

## Firmware check and guide

- `workers::check_firmware` asks `launcher.keychron.com/vapi/v2/product/<VID and PID as one number>`, the same place as Keychron's launcher, at startup, once a day, and when the page sees another version. It isn't documented, so anything unexpected reads as "couldn't look".
- The version on the keyboard comes from USB (`bcdDevice`), so the check never talks to the keyboard.
- The user does the update, on Keychron's site. The guide shows the steps only after every warning is ticked, stays open while the keyboard is unplugged, and stops the 2 s question so it doesn't get in the launcher's way.
- The steps are Keychron's. The Linux permission is QMK's rule for STM32 chips in update mode. Nobody has done an update with the guide yet.

## What the firmware does differently (1.1.2)

- A light save (`09`) keeps only one value, and only if exactly one was set since the last save. `via::save` sends and saves them one by one.
- Brightness reads back about 1 lower than it was set. So write it only when the user changed it, or it creeps down.
- The zones effect (24) overwrites the speed and color. After leaving it both are sent again.
- While the lights are off it ignores brightness, speed and color, and still says OK. They are sent again when the lights go on, and the slider is hidden until then.
- While the last byte of the macro memory isn't 0 it plays no macro. A write that broke off leaves it that way (`Live::macros_off`), and the next Save writes them all again. After a replug they can be half old, half new, so the page says to check them first.
- The Mac layers have their own codes for Option and Command (0x7E00 to 0x7E03). A recording turns them into the normal ones.
- An unknown command comes back with 0xFF as its first byte.

## Adding a board

1. Add its product ID and interface to the udev rule in `install.sh`; it only opens the settings channel. Put Keychron's VIA file (`keyboards/keychron/<board>/via_json/`) in `assets/keyboards/` and add it to `BOARDS`.
2. Check it against `info.json` in the same folder: the V6 Max file has right Shift and number pad 0 one column off, corrected in our copy. Every key except the knob must have a light in what command `A8 06` answers.
3. Run the hardware test on a real one.

## Check by hand

`cargo test on_a_real_v6_max -- --ignored` changes keys, lights, macros and the rest on a connected V6 Max and puts everything back.

- Key test: every key lights up in the right place, right Shift and number pad 0 too.
- Change a key, Save, unplug and replug: it is still changed. Throw away keeps the old one.
- Record a macro, put it on a key, press it in a text editor.
- Unplug in the middle of editing: "not connected", and the page comes back on replug.
