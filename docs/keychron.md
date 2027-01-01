# Keychron keyboards

Code: `src/via.rs` (protocol), `src/keycodes.rs` (key codes ↔ names), `src/keychron.rs` (the card on the Keyboard page), the `keychron` worker in `src/workers.rs`. Linux only, over the cable. Supported: V6 Max ANSI with knob (3434:0960).

It speaks VIA, the protocol Keychron's own launcher uses: 32-byte questions on a raw HID channel (usage page 0xFF60) next to the typing one. Keys, lights and macros live in the keyboard. Nothing sits between the keyboard and the system, so a hang here can't stop it from typing. Source for every command and limit: Keychron's firmware, github.com/Keychron/qmk_firmware.

## Editing

- `Live::cfg` is the draft, `Live::saved` is what the keyboard keeps. Only Save writes, except that lights are previewed live and go back on "Throw away".
- After a failed write the worker reads the keyboard again and the edits stay (`keep_edits`).
- "Are you sure?" comes when a code that `keycodes::lost` knows (Esc, Enter, Shift, letters, …) is on no key any more, per position of the Mac/Windows switch.
- The first read stores everything in `~/.config/rig-hub/keychron-0960-before.json`. Without that file there is no editing: it is the only way back to what the user had.
- The factory reset (command 0x06) is immediate. Macros and lights stay.

## Never

- Never send 0x0A, 0x0B, 0xAA or 0xAB: firmware update mode, erase, factory commands.
- Never write a code `keycodes::dangerous` names, not even from an imported file: pressing it starts the update mode or wipes the keyboard.
- No firmware updates: one that breaks off can leave the keyboard dead. The page links to Keychron's site.

## What the firmware does differently (1.1.2)

- A light save (`09`) keeps only one value, and only if exactly one was set since the last save. `via::save` sends and saves them one by one.
- Brightness reads back about 1 lower than it was set. So write it only when the user changed it, or it creeps down.
- The zones effect (24) overwrites the speed and color. After leaving it both are sent again.
- An unknown command comes back with 0xFF as its first byte.

## Adding a board

1. Put Keychron's VIA file (`keyboards/keychron/<board>/via_json/`) in `assets/keyboards/` and add it to `BOARDS`.
2. Check it against `info.json` in the same folder: the V6 Max file has right Shift and number pad 0 one column off, corrected in our copy. Every key except the knob must have a light in what command `A8 06` answers.
3. Run the hardware test on a real one.

## Check by hand

`cargo test on_a_real_v6_max -- --ignored` changes keys, lights, macros and the rest on a connected V6 Max and puts everything back.

- Key test: every key lights up in the right place, right Shift and number pad 0 too.
- Change a key, Save, unplug and replug: it is still changed. Throw away keeps the old one.
- Record a macro, put it on a key, press it in a text editor.
- Unplug in the middle of editing: "not connected", and the page comes back on replug.
