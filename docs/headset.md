# Headset and mic

Code: `src/audio.rs` (`headsetcontrol`, `amixer`, `upower --dump`, the HS80 MAX reads), the `headset` and `mic` workers in `src/workers.rs`. [corsair-plan.md](corsair-plan.md) has the protocol research and sources for the HS80 MAX.

## headsetcontrol's odd answers

- **Exit 1 with an empty device list** means no headset is reachable (e.g. the headset is off). That's normal: `audio::headset()` skips the exit check and parses stdout.
- **Exit 0 for a rejected setting** (checked in the 4.0.0 and 4.4.0 source), with the reason on stdout. "No supported device found" is on stdout too. So `parse_set_output` counts a setting as taken only when stdout has the "Successfully set …" line.
- Don't switch setting commands to `-o json`: before 4.4 that also reads every other property back, which takes seconds on some headsets.
- With two supported headsets plugged in it refuses settings ("Multiple devices, specify with -d").

## Battery states

- `Off`: the receiver answers but the headset doesn't (`BATTERY_UNAVAILABLE`). `Absent`: no battery object and no `CAP_BATTERY_STATUS` (wired).
- `usable()` is false only for `Off`: nothing is re-sent and no retry is used up until it is switched on. `Absent` is usable.

## Sidetone and auto-off

headsetcontrol can't read these back, so Rig Hub remembers what the headset last accepted ("confirmed").

- **Never push a value the user didn't set.** `Settings.sidetone` and `idle_minutes` are `Option<u32>`; `None` = never set (the sliders show 0 and 10 min). A saved value outside the UI range (sidetone over 128, auto-off over 90) loads as `None`. Never clamp it: a clamped 500 would send the loudest sidetone.
- **Confirmed values** are in `State.conf_sidetone` / `conf_idle`. They are filled from Settings once at startup, so a restarted worker keeps them.
- **A rejected change is undone** (`set_or_revert`): the slider moves at once (headsetcontrol takes about 170 ms), and the last confirmed value comes back if the headset says no. That happens only while the command is still the newest edit of that field. Every save bumps a counter (`sidetone_seq` / `idle_seq`) and the command carries it, so an old failure can't undo a newer edit, even one with the same value.
- Only confirmed values reach disk. A timeout rolls back the slider until a retry succeeds. A newer edit cancels the old retry.
- Settings follow the model name reported by HeadsetControl. The first detected model inherits settings from older files without a name. Switching models parks confirmed values in `other_headsets` and cancels retries. A queued slider change checks the live model again before writing. Two devices reporting the same name cannot be told apart.
- **Re-send on reconnect** (`reapply`): when the headset shows up at startup, or a poll had caught it missing or off, the worker sends the confirmed values again. It reads `State.conf_*`, not `Settings`: a fresh install then pushes no defaults, and an edit still in the queue is sent by its own command. A power cycle that fits between two polls isn't noticed.
- **The poll time is fixed** (`HEADSET_POLL`, 5 s). `recv_tick` handles a queued command without counting it as a poll, so a burst of commands can't use up the few retries early.
- Settings files from alpha.6 always hold plain values, defaults included. After an upgrade they load as "set" and are sent once (see `CHANGELOG.md`).

## HS80 MAX: charging and boom mute

- HeadsetControl gives the percent only. Charging is one GET of Bragi property 0x10, mute a GET of 0xa6, on the same open. (Bragi is Corsair's USB protocol.) HeadsetControl must be 4.0.0 or newer; older ones don't find the receiver, so these reads never run.
- **Replies don't name the property**, so never leave a second answer in the queue: "charging" then reads as "mic muted". `hs80_get` drains the queue, sends once, skips reports that don't parse for 500 ms, and only then sends one more time. If the queue cannot be drained, the read stops. A failed or retried charge GET skips mute for that poll because a late second charge reply can look like a muted mic.
- Mute accepts only byte 4 = 0 or 1 with a high byte of 0. Anything else stays hidden.
- It opens usage page 0xFF42, usage 0x0001. If hidapi reports no usage page at all, it falls back to USB interface 4 without checking the usage, so those reads aren't verified as the right collection. Never write to a collection with another usage.
- The reads must not send the software-mode switch (`02 08 01 03 00 02`): it takes the headset over and pops the audio.

## Check by hand

Dev rig: Corsair HS80 MAX (receiver 1b1c:0a97), Blue Yeti.

- HS80 MAX: plug and unplug the USB-C cable; the card says "charging", then "on battery". Flip the boom; the card says "Mic muted" only while it is up. The percent still comes from headsetcontrol.
- Sidetone, auto-off, both again after a reconnect, the low-battery warning.
- Mic (Blue Yeti): mute in sync with its button, gain, monitoring. A refused mute goes back to the last capture switch amixer confirmed, including after two failed clicks in a row.
